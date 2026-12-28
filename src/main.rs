use clap::Parser;
use kdam::{BarExt, Spinner, tqdm};
use rand::Rng;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::io::prelude::*;
use std::path::PathBuf;
use std::process::exit;
use std::sync::{Mutex, OnceLock, mpsc};
use std::thread;
use std::time::Duration;
use std::time::Instant;
use tabled::{
    Table,
    settings::{
        Alignment, Concat, Modify, Panel, Remove, Span, Style,
        object::{Cell, Columns, Segment},
    },
};
use tokio::time::sleep;
pub mod analysis;
pub mod core;
#[cfg(test)]
mod dependency_tests;
pub mod model;
pub mod simulation;
use analysis::{
    ConflictItem, SelectionPhase, build_wish_rows_no_estimate, compute_best_case_credits,
    credit_limit_note, find_conflicts, format_credits, format_vacancy_message,
    parse_course_page_html,
};
use core::{
    extract_student_identity, fetch_all_courses, get_course_info, get_semester,
    preprocess_file_content,
};
use model::Course;
use simulation::{
    DEFAULT_TRIALS, Scenario, SimulationContext, compare_wish_orders, format_skip_range,
    resolve_need_codes, resolve_want_code,
};

#[derive(Parser, Debug)]
#[command(author, about = "台灣科技大學\n選課志願序小幫手", long_about)]
struct Args {
    #[arg(required = false)]
    file_path: Option<String>,
    /// 選課階段：pre 使用初選人數上限，adddrop 使用加退選人數上限
    #[arg(long, value_enum)]
    phase: Option<SelectionPhase>,
    /// 最想上的課程代碼（略過互動詢問）
    #[arg(long)]
    want: Option<String>,
    /// 至少要上其中一門的課程代碼，以逗號分隔（略過互動詢問）
    #[arg(long)]
    need: Option<String>,
}

/// 課程空缺狀態追蹤
#[derive(Default)]
struct CourseVacancyState {
    had_vacancy: bool,                       // 上次是否有空缺
    notification_count: u32,                 // 已發送通知次數
    last_notification_time: Option<Instant>, // 上次發送通知的時間
}

/// 設定檔案結構
#[derive(Serialize, Deserialize, Default)]
struct AppConfig {
    last_courses: Option<String>,
    ntfy_topic: Option<String>,
}

fn get_config_path() -> anyhow::Result<PathBuf> {
    Ok(std::env::current_exe()?
        .parent()
        .ok_or_else(|| anyhow::anyhow!("找不到設定檔目錄"))?
        .join("course_assistant_config.json"))
}

fn load_config_from(path: &std::path::Path) -> anyhow::Result<AppConfig> {
    match std::fs::read_to_string(path) {
        Ok(content) => Ok(serde_json::from_str(&content)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(AppConfig::default()),
        Err(e) => Err(e.into()),
    }
}

fn save_config_to(path: &std::path::Path, config: &AppConfig) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("找不到設定檔目錄"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(serde_json::to_string_pretty(config)?.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn http_client() -> reqwest::Result<Client> {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
}

fn get_process_bar(count: usize) -> impl BarExt {
    tqdm!(
        total = count,
        force_refresh = true,
        bar_format = "{desc suffix=' '}|{animation}| {spinner} {count}/{total} [{percentage:.0}%] in {elapsed human=true} ({rate:.1}/s, eta: {remaining human=true})",
        spinner = Spinner::new(
            &[
                "▁▂▃",
                "▂▃▄",
                "▃▄▅",
                "▄▅▆",
                "▅▆▇",
                "▆▇█",
                "▇█▇",
                "█▇▆",
                "▇▆▅",
                "▆▅▄",
                "▅▄▃",
                "▄▃▂",
                "▃▂▁"
            ],
            30.0,
            1.0,
        )
    )
}

/// 播放系統嗶聲
fn play_beep() {
    // 跨平台的嗶聲提醒
    print!("\x07");
    io::stdout().flush().unwrap();
}

/// 顯示視覺提醒
fn show_visual_alert(course_code: &str) {
    println!("\n{}", "\\".repeat(50));
    println!("{}", "\\".repeat(50));
    println!("{}", "\\".repeat(50));
    println!("🔔 課程有空缺！ 🔔");
    println!("課程代碼: {}", course_code);
    println!("{}", "/".repeat(50));
    println!("{}", "/".repeat(50));
    println!("{}", "/".repeat(50));
}

// One reader owns stdin for the lifetime of the process, including between menus.
fn input_receiver() -> &'static Mutex<mpsc::Receiver<io::Result<String>>> {
    static INPUT: OnceLock<Mutex<mpsc::Receiver<io::Result<String>>>> = OnceLock::new();
    INPUT.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in io::stdin().lock().lines() {
                let failed = line.is_err();
                if tx.send(line).is_err() || failed {
                    break;
                }
            }
        });
        Mutex::new(rx)
    })
}

fn read_input(prompt: &str) -> String {
    print!("{}", prompt);
    io::stdout().flush().unwrap();
    match input_receiver().lock().unwrap().recv() {
        Ok(Ok(line)) => line.trim().to_string(),
        Ok(Err(e)) => {
            eprintln!("讀取輸入失敗: {e}");
            exit(1);
        }
        Err(_) => exit(0),
    }
}

async fn wait_for_quit(receiver: &Mutex<mpsc::Receiver<io::Result<String>>>) {
    loop {
        match receiver.lock().unwrap().try_recv() {
            Ok(Ok(line)) if line.trim().eq_ignore_ascii_case("q") => return,
            Ok(Err(e)) => {
                eprintln!("讀取輸入失敗: {e}");
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => return,
            _ => {}
        }
        sleep(Duration::from_millis(100)).await;
    }
}

fn ensure_ntfy_topic(config: &mut AppConfig) -> &str {
    // Repair the unreleased 71-character format without reducing its randomness.
    if let Some(topic) = config.ntfy_topic.as_mut()
        && topic.len() == 71
        && topic.starts_with("course-")
        && topic[7..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        topic.drain(..7);
    }
    config.ntfy_topic.get_or_insert_with(|| {
        let bytes: [u8; 32] = rand::rng().random();
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    })
}

async fn send_vacancy_notification(
    client: &Client,
    base_url: &str,
    topic: &str,
    title: &str,
    message: &str,
    state: &mut CourseVacancyState,
) -> Result<(), Box<dyn std::error::Error>> {
    send_notification_to(client, base_url, topic, title, message, 4).await?;
    state.notification_count += 1;
    state.last_notification_time = Some(Instant::now());
    Ok(())
}

impl CourseVacancyState {
    fn should_notify(&self, now: Instant) -> bool {
        self.notification_count < 12
            && self
                .last_notification_time
                .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(300))
    }
}

async fn until_quit(
    receiver: &Mutex<mpsc::Receiver<io::Result<String>>>,
    work: impl std::future::Future<Output = ()>,
) {
    tokio::select! {
        biased;
        _ = wait_for_quit(receiver) => {}
        _ = work => {}
    }
}

async fn send_notification_to(
    client: &Client,
    base_url: &str,
    topic: &str,
    title: &str,
    message: &str,
    priority: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let url = format!("{}/{}", base_url.trim_end_matches('/'), topic);

    let response = client
        .post(&url)
        .header("Title", title)
        .header("Priority", priority.to_string())
        .header("Tags", "mortar_board,bell")
        .body(message.to_string())
        .send()
        .await?;

    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!("通知發送失敗: {}", response.status()).into())
    }
}

/// 顯示主選單並取得使用者選擇
fn show_main_menu() -> u32 {
    loop {
        println!("\n========================================");
        println!("      台科大選課助理 - 主選單");
        println!("========================================");
        println!("1. 執行原始選課分析功能");
        println!("2. 執行課程監測功能");
        println!("0. 結束程式");
        println!("========================================");

        let input = read_input("請選擇功能 (0-2): ");

        match input.parse::<u32>() {
            Ok(n) if n <= 2 => return n,
            _ => println!("❌ 無效的選項，請輸入 0-2 之間的數字"),
        }
    }
}

/// 解析課程代碼輸入（支援逗號分隔，允許有空格）
fn parse_course_codes(input: &str) -> Vec<String> {
    input
        .split(',')
        .map(|s| s.trim().to_uppercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 驗證課程代碼格式
fn validate_course_code(code: &str) -> bool {
    // 課程代碼格式: [A-Z]{2}[G|1-9]{1}[AB|0-9]{3}[0|1|3|5|7]{1}[0-9]{2}
    if code.len() != 9 {
        return false;
    }

    let chars: Vec<char> = code.chars().collect();

    // 前兩位是大寫字母
    if !chars[0].is_ascii_uppercase() || !chars[1].is_ascii_uppercase() {
        return false;
    }

    // 第三位是 G 或 1-9
    if chars[2] != 'G' && !('1'..='9').contains(&chars[2]) {
        return false;
    }

    // 第四到六位是 A、B 或 0-9
    for ch in chars.iter().take(6).skip(3) {
        if *ch != 'A' && *ch != 'B' && !ch.is_ascii_digit() {
            return false;
        }
    }

    // 第七位是 0、1、3、5、7
    if !['0', '1', '3', '5', '7'].contains(&chars[6]) {
        return false;
    }

    // 最後兩位是數字
    if !chars[7].is_ascii_digit() || !chars[8].is_ascii_digit() {
        return false;
    }

    true
}

fn select_phase(
    cli_phase: Option<SelectionPhase>,
    default: SelectionPhase,
    heading: &str,
) -> SelectionPhase {
    if let Some(phase) = cli_phase {
        return phase;
    }
    let default_hint = match default {
        SelectionPhase::Preregistration => "Enter = 1. 初選",
        SelectionPhase::AddDrop => "Enter = 2. 加退選",
    };
    loop {
        println!("\n{heading}");
        println!("1. 初選（初選人數上限，限舊生）");
        println!("2. 加退選／新生第一學期初選（加退選人數上限）");
        let input = read_input(&format!("請選擇階段 (1/2，{default_hint}): "));
        if let Some(phase) = SelectionPhase::parse_input(&input, default) {
            println!("✓ 已選擇階段: {}", phase.label());
            return phase;
        }
        println!("❌ 無效的選項，請輸入 1、2 或直接按 Enter");
    }
}

/// 帶重試機制的課程資訊查詢
async fn get_course_info_with_retry(
    client: &Client,
    semester: &str,
    course_id: &str,
    phase: SelectionPhase,
    max_attempts: u32,
) -> Result<Course, String> {
    let mut retries = 0;

    loop {
        match get_course_info(client, semester, course_id.to_string(), None, phase).await {
            Ok(course) => return Ok(course),
            Err(e) => {
                retries += 1;
                if retries >= max_attempts {
                    return Err(format!("查詢失敗（共嘗試 {} 次）: {}", max_attempts, e));
                }

                // 指數退避重試
                let wait_time = Duration::from_secs(2u64.pow(retries.min(5)));
                eprintln!(
                    "⚠️  查詢 {} 失敗，{}秒後重試 ({}/{})...",
                    course_id,
                    wait_time.as_secs(),
                    retries,
                    max_attempts
                );
                sleep(wait_time).await;
            }
        }
    }
}

/// Configure monitoring before polling; configuration failures stop the operation.
async fn monitor_courses(cli_phase: Option<SelectionPhase>) -> anyhow::Result<()> {
    let client = http_client()?;
    let semester = get_semester(&client).await?;
    println!("\n當前學期: {semester}");
    let phase = select_phase(
        cli_phase,
        SelectionPhase::AddDrop,
        "請選擇監測人數上限使用的選課階段:",
    );
    let path = get_config_path()?;
    let mut config = load_config_from(&path)?;
    let previous_topic = config.ntfy_topic.clone();
    let topic = ensure_ntfy_topic(&mut config).to_string();
    let migrated = previous_topic.as_deref() != Some(&topic);
    save_config_to(&path, &config)?;
    if migrated {
        println!("通知頻道已升級，請在 ntfy app 重新訂閱下方頻道。");
    }
    println!("ntfy topic: {topic}\n請勿公開此頻道；它不是加密或身分驗證。");

    loop {
        let input = if let Some(previous) = config.last_courses.as_ref() {
            println!("上次查詢的課程清單: {previous}");
            if confirms_default(&read_input("是否沿用上次的課程清單？(Y/n): ")) {
                previous.clone()
            } else {
                read_input("請輸入課程代碼（逗號分隔）: ")
            }
        } else {
            read_input("請輸入課程代碼（逗號分隔）: ")
        };
        let codes = parse_course_codes(&input);
        let invalid: Vec<_> = codes
            .iter()
            .filter(|code| !validate_course_code(code))
            .collect();
        if codes.is_empty() || !invalid.is_empty() {
            println!("請輸入有效課程代碼，例如 CS1001301。無效代碼: {invalid:?}");
            config.last_courses = None;
            if confirms_default(&read_input("是否重新輸入？(Y/n): ")) {
                continue;
            }
            return Ok(());
        }
        config.last_courses = Some(codes.join(","));
        save_config_to(&path, &config)?;
        start_monitoring(&client, &semester, codes, &topic, phase).await;
        return Ok(());
    }
}

fn confirms_default(input: &str) -> bool {
    input.is_empty() || input.eq_ignore_ascii_case("y") || input.eq_ignore_ascii_case("yes")
}

/// 解析時間間隔輸入（支持h=小時, m=分鐘）
fn parse_time_interval(input: &str) -> Option<u64> {
    let input = input.trim().to_lowercase();

    // 解析格式如: 3h, 10m, 1h30m, 2h30m50
    let mut total_seconds: u64 = 0;
    let mut current_number = String::new();

    for ch in input.chars() {
        if ch.is_ascii_digit() {
            current_number.push(ch);
        } else if ch == 'h' {
            if let Ok(hours) = current_number.parse::<u64>() {
                total_seconds = total_seconds.checked_add(hours.checked_mul(3600)?)?;
                current_number.clear();
            } else {
                return None;
            }
        } else if ch == 'm' {
            if let Ok(minutes) = current_number.parse::<u64>() {
                total_seconds = total_seconds.checked_add(minutes.checked_mul(60)?)?;
                current_number.clear();
            } else {
                return None;
            }
        } else if !ch.is_whitespace() {
            return None; // 無效字符
        }
    }

    // 處理剩餘的數字（視為秒數）
    if !current_number.is_empty() {
        if let Ok(seconds) = current_number.parse::<u64>() {
            total_seconds = total_seconds.checked_add(seconds)?;
        } else {
            return None;
        }
    }

    if total_seconds > 0 && total_seconds <= 86400 {
        Some(total_seconds)
    } else {
        None
    }
}

/// 開始監測課程
async fn start_monitoring(
    client: &Client,
    semester: &str,
    course_codes: Vec<String>,
    ntfy_topic: &str,
    phase: SelectionPhase,
) {
    // 詢問查詢間隔
    let interval = loop {
        let input = read_input(
            "\n請輸入查詢間隔（預設 5 秒，按 Enter 使用預設值）\n支援格式: 數字(秒), 3h(小時), 10m(分鐘), 1h30m(組合): ",
        );

        if input.is_empty() {
            break 5;
        }

        match parse_time_interval(&input) {
            Some(n) => {
                println!("✓ 已設定查詢間隔: {} 秒", n);
                break n;
            }
            None => println!("❌ 無效的時間格式，請重新輸入"),
        }
    };

    println!("\n========================================");
    println!("開始監測以下課程:");
    for code in &course_codes {
        println!("  - {}", code);
    }
    println!("選課階段: {}", phase.label());
    println!("查詢間隔: {} 秒（含隨機延遲 ±2 秒）", interval);
    println!("通知設定: 發現空缺後每 5 分鐘通知一次，最多 12 次");
    println!("通知 Topic: {}", ntfy_topic);
    println!("提示: 隨時輸入 Q 然後按 Enter 可結束監測");
    println!("========================================\n");

    // 初始化課程狀態追蹤
    let mut course_states: HashMap<String, CourseVacancyState> = HashMap::new();
    for code in &course_codes {
        course_states.insert(code.clone(), CourseVacancyState::default());
    }

    until_quit(
        input_receiver(),
        poll_courses(
            client,
            semester,
            &course_codes,
            ntfy_topic,
            phase,
            interval,
            &mut course_states,
        ),
    )
    .await;
    println!("\n✓ 已停止監測，返回主選單...");
}

async fn poll_courses(
    client: &Client,
    semester: &str,
    course_codes: &[String],
    ntfy_topic: &str,
    phase: SelectionPhase,
    interval: u64,
    course_states: &mut HashMap<String, CourseVacancyState>,
) {
    let mut iteration = 0;

    loop {
        iteration += 1;
        println!(
            "\n[第 {} 次查詢] {}",
            iteration,
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        );
        println!("{}", "-".repeat(80));

        for course_code in course_codes {
            match get_course_info_with_retry(client, semester, course_code, phase, 3).await {
                Ok(course) => {
                    let current_students: i32 = course.student_count;
                    let has_vacancy = course.capacity.is_vacant(current_students);
                    let vacancy_symbol = if has_vacancy {
                        "✅ 有空缺"
                    } else {
                        "❌ 已滿"
                    };

                    println!(
                        "{} | {} | 選課人數: {}/{} | {}",
                        course_code,
                        course.course_name,
                        current_students,
                        course.student_limit,
                        vacancy_symbol
                    );

                    // 獲取課程狀態
                    let state = course_states.get_mut(course_code).unwrap();
                    let now = Instant::now();

                    // 檢查是否需要發送通知
                    if has_vacancy {
                        let contents = course.contents.trim();
                        if !contents.is_empty() {
                            println!("  備註: {contents}");
                        }
                        println!(
                            "  提醒: 有空缺不代表符合修課資格（可能受班級或系所限制），請以學校系統為準。"
                        );
                        // 如果有空缺
                        play_beep();
                        show_visual_alert(course_code);
                        play_beep();
                        play_beep();

                        // 檢查是否需要發送 ntfy 通知
                        if state.should_notify(now) {
                            let title = format!("🎓 {} 有空缺！", course_code);
                            let message =
                                format_vacancy_message(&course, state.notification_count + 1);

                            match send_vacancy_notification(
                                client,
                                "https://ntfy.sh",
                                ntfy_topic,
                                &title,
                                &message,
                                state,
                            )
                            .await
                            {
                                Ok(_) => {
                                    println!("  📱 已發送通知 ({}/12)", state.notification_count)
                                }
                                Err(e) => eprintln!("  ⚠️  通知發送失敗: {}", e),
                            }
                        }

                        state.had_vacancy = true;
                    } else {
                        // 如果沒有空缺
                        if state.had_vacancy {
                            // 之前有空缺，現在沒有了，發送通知
                            let title = format!("❌ {} 已滿額", course_code);
                            let node_display = if course.node.trim().is_empty() {
                                "未提供"
                            } else {
                                course.node.trim()
                            };
                            let mut message = format!(
                                "課程名稱: {}\n上課時間: {}\n選課人數: {}/{}\n",
                                course.course_name,
                                node_display,
                                current_students,
                                course.student_limit
                            );
                            let contents = course.contents.trim();
                            if !contents.is_empty() {
                                message.push_str(&format!("備註: {contents}\n"));
                            }
                            message.push_str("\n該課程已被選滿，請繼續關注其他時段");

                            match send_notification_to(
                                client,
                                "https://ntfy.sh",
                                ntfy_topic,
                                &title,
                                &message,
                                3,
                            )
                            .await
                            {
                                Ok(_) => println!("  📱 已發送『課程已滿』通知"),
                                Err(e) => eprintln!("  ⚠️  通知發送失敗: {}", e),
                            }

                            // 重置狀態
                            state.had_vacancy = false;
                            state.notification_count = 0;
                            state.last_notification_time = None;
                        }
                    }
                }
                Err(e) => {
                    println!("{} | ❌ 代碼無效或查詢失敗: {}", course_code, e);
                }
            }
        }

        // 隨機延遲（模擬真人行為）
        let mut rng = rand::rng();
        let jitter: f64 = rng.random_range(-2.0..=2.0);
        let wait_time = (interval as f64 + jitter).max(1.0);
        let wait_duration = Duration::from_secs_f64(wait_time);

        println!("\n等待 {:.1} 秒後進行下次查詢...", wait_time);

        wait_interval(wait_duration).await;
    }
}

async fn wait_interval(duration: Duration) {
    let start = Instant::now();
    while let Some(remaining) = duration.checked_sub(start.elapsed()) {
        print!(
            "\r倒數計時: {:.1} 秒 | 輸入 Q 然後按 Enter 結束監測",
            remaining.as_secs_f64()
        );
        io::stdout().flush().unwrap();
        sleep(remaining.min(Duration::from_millis(100))).await;
    }
    println!();
}

fn prompt_want_index(wishes: &[analysis::WishEntry], courses: &HashMap<String, &Course>) -> usize {
    let default_idx = wishes
        .iter()
        .position(|w| courses.contains_key(&w.course_id))
        .unwrap_or(0);
    loop {
        let default_code = &wishes[default_idx].course_id;
        let input = read_input(&format!(
            "\n最想上的課（輸入課程代碼，按 Enter 預設為志願 {} {default_code}）: ",
            wishes[default_idx].rank
        ));
        if input.is_empty() {
            return default_idx;
        }
        match resolve_want_code(&input, wishes, courses) {
            Ok(idx) => return idx,
            Err(msg) => println!("❌ {msg}，請重新輸入"),
        }
    }
}

fn prompt_need_indices(
    wishes: &[analysis::WishEntry],
    courses: &HashMap<String, &Course>,
) -> Vec<usize> {
    loop {
        let input = read_input("至少要上其中一門的課（逗號分隔課程代碼，按 Enter 表示無）: ");
        if input.is_empty() {
            return Vec::new();
        }
        match resolve_need_codes(&input, wishes, courses) {
            Ok(indices) => return indices,
            Err(msg) => println!("❌ {msg}，請重新輸入"),
        }
    }
}

fn run_order_comparison_ui(
    ctx: &SimulationContext,
    wishes: &[analysis::WishEntry],
    courses: &HashMap<String, &Course>,
    cli_want: Option<&str>,
    cli_need: Option<&str>,
) -> anyhow::Result<()> {
    let fav_idx = match cli_want {
        Some(raw) => resolve_want_code(raw, wishes, courses)
            .map_err(|e| anyhow::anyhow!("--want 參數錯誤：{e}"))?,
        None => prompt_want_index(wishes, courses),
    };
    let need_indices = match cli_need {
        Some(raw) => resolve_need_codes(raw, wishes, courses)
            .map_err(|e| anyhow::anyhow!("--need 參數錯誤：{e}"))?,
        None => prompt_need_indices(wishes, courses),
    };

    let result = compare_wish_orders(ctx, fav_idx, &need_indices);
    println!("\n【志願序比較結果】");
    if result.kept_original {
        println!("目前順序在已比較的候選順序中已是最佳解（未窮舉所有可能排列，僅供參考）。");
        return Ok(());
    }

    println!("建議順序（僅依假設情境提供參考，程式不會修改學校系統資料，且未窮舉所有排列）：");
    for (i, &ci) in result.best.order.iter().enumerate() {
        let suffix = if ctx.is_known(ci) {
            String::new()
        } else {
            "（查詢失敗，已排除於模擬）".to_string()
        };
        println!(
            "{}. {} {}{}",
            i + 1,
            ctx.course_id(ci),
            ctx.course_name(ci),
            suffix
        );
    }

    #[derive(tabled::Tabled)]
    struct CompareRow {
        #[tabled(rename = "指標")]
        metric: String,
        #[tabled(rename = "分散")]
        flat: String,
        #[tabled(rename = "依類型")]
        typed: String,
        #[tabled(rename = "搶課")]
        rush: String,
    }

    let fmt_pct_pair =
        |a: f64, b: f64| -> String { format!("{:.0}% → {:.0}%", a * 100.0, b * 100.0) };
    let mut cmp_rows = vec![CompareRow {
        metric: format!("最想上（{}）", ctx.course_id(fav_idx)),
        flat: fmt_pct_pair(
            result.original.scenarios[0].fav_prob,
            result.best.scenarios[0].fav_prob,
        ),
        typed: fmt_pct_pair(
            result.original.scenarios[1].fav_prob,
            result.best.scenarios[1].fav_prob,
        ),
        rush: fmt_pct_pair(
            result.original.scenarios[2].fav_prob,
            result.best.scenarios[2].fav_prob,
        ),
    }];
    if result.has_needed {
        cmp_rows.push(CompareRow {
            metric: "至少一門".to_string(),
            flat: fmt_pct_pair(
                result.original.scenarios[0].need_prob,
                result.best.scenarios[0].need_prob,
            ),
            typed: fmt_pct_pair(
                result.original.scenarios[1].need_prob,
                result.best.scenarios[1].need_prob,
            ),
            rush: fmt_pct_pair(
                result.original.scenarios[2].need_prob,
                result.best.scenarios[2].need_prob,
            ),
        });
    }
    cmp_rows.push(CompareRow {
        metric: "平均學分".to_string(),
        flat: format!(
            "{:.1} → {:.1}",
            result.original.scenarios[0].avg_credits, result.best.scenarios[0].avg_credits
        ),
        typed: format!(
            "{:.1} → {:.1}",
            result.original.scenarios[1].avg_credits, result.best.scenarios[1].avg_credits
        ),
        rush: format!(
            "{:.1} → {:.1}",
            result.original.scenarios[2].avg_credits, result.best.scenarios[2].avg_credits
        ),
    });

    let mut cmp_table = Table::new(&cmp_rows);
    cmp_table
        .modify(Segment::all(), Alignment::center())
        .with(Style::ascii_rounded())
        .with(Panel::header("目前順序 → 建議順序"));
    println!("{cmp_table}");

    if !result.sacrifices.is_empty() {
        println!("\n代價（任一情境實際選上機率下降 10 個百分點以上）：");
        for item in &result.sacrifices {
            let detail = item
                .drops
                .iter()
                .map(|(sc, from, to)| format!("{sc}: {from:.0}% → {to:.0}%"))
                .collect::<Vec<_>>()
                .join("；");
            println!("- {} {}：{detail}", item.course_id, item.course_name);
        }
    }

    println!("\n註：以上為假設情境下的模擬建議，程式不會更動學校選課系統上的任何資料。");
    Ok(())
}

/// 原始選課分析功能
async fn run_original_analysis(
    file_path: String,
    cli_phase: Option<SelectionPhase>,
    cli_want: Option<&str>,
    cli_need: Option<&str>,
) -> anyhow::Result<()> {
    let file_content = std::fs::read_to_string(&file_path)?;
    let processed_html = preprocess_file_content(&file_content);
    let page = parse_course_page_html(&processed_html);
    let course_ids = page.all_course_ids();

    let phase = if let Some(phase) = cli_phase {
        println!("✓ 已指定分析階段: {}", phase.label());
        phase
    } else if page.has_cart_table {
        println!(
            "偵測到初選登記選課頁面，預設使用初選人數上限；若需改用加退選人數上限，請加上 --phase adddrop。"
        );
        SelectionPhase::Preregistration
    } else {
        select_phase(
            None,
            SelectionPhase::Preregistration,
            "未偵測到初選登記選課頁面，請選擇分析階段:",
        )
    };

    let client = http_client()?;
    let semester = get_semester(&client).await?;

    let need_pe_identity = course_ids.iter().any(|id| id.starts_with("PE"));
    let need_identity_extraction = need_pe_identity || page.has_wish_order();
    // Try to extract student identity from the HTML file for PE limits and credit-limit checks.
    let student_identity = if need_identity_extraction {
        match extract_student_identity(&processed_html) {
            Ok(identity) => {
                println!(
                    "✓ 成功提取學生身份資訊: {} {} {}",
                    identity.program_type, identity.department, identity.grade
                );
                Some(identity)
            }
            Err(err) => {
                if need_pe_identity {
                    println!("⚠ 無法提取學生身份資訊，將使用一般計算方式計算體育課人數");
                    eprintln!("錯誤詳細: {}", err);
                }
                None
            }
        }
    } else {
        None
    };

    let mut pb = get_process_bar(course_ids.len());
    let callback = || {
        let _ = pb.update(1);
    };

    let (mut safe_courses, mut unsafe_courses, unknown_courses) = fetch_all_courses(
        course_ids,
        &client,
        &semester,
        student_identity.clone(),
        phase,
        callback,
    )
    .await;

    for (course_id, err) in &unknown_courses {
        eprint!("\n警告: 無法取得課程資料 {course_id}: {err}");
    }
    println!();

    if page.has_wish_order() {
        let all_courses: Vec<&Course> = safe_courses.iter().chain(unsafe_courses.iter()).collect();
        let course_map: HashMap<String, &Course> = all_courses
            .iter()
            .map(|&c| (c.course_id.clone(), c))
            .collect();
        let show_estimate = phase == SelectionPhase::Preregistration;

        if show_estimate {
            let ctx = SimulationContext::new(
                &page.wishes,
                &page.pre_assigned,
                &course_map,
                student_identity.as_ref(),
                DEFAULT_TRIALS,
            );
            let initial_order: Vec<usize> = (0..page.wishes.len()).collect();
            let eval = ctx.evaluate_order(&initial_order, None, &[]);
            let sim_rows = ctx.format_wish_rows(&eval);

            let mut table = Table::new(&sim_rows);
            table
                .modify(Segment::all(), Alignment::center())
                .with(Style::ascii_rounded())
                .with(Panel::header(format!(
                    "{}學年期 選課志願序分析結果（{}）",
                    semester,
                    phase.label()
                )));
            println!("{table}");

            println!("\n說明：");
            println!(
                "- 三種情境皆為假設（非統計資料，因對手志願序不公開）：「分散」假設各類課程皆平均落在第 1–6 志願；「依類型」假設語言/通識較靠前（1–3）、系上課程較靠後（3–8）、國防與體育為 1–6；「搶課」假設語言/通識為 1–2、國防為 1–3、系上與體育為 1–6。"
            );
            println!(
                "- 「比例機率(%)」忽略志願順序，等同第 1 志願最壞情況（所有對手都填第 1 志願）的基準值；三情境欄位則為含個人衝堂、學分/通識/體育上限略過，以及「前一志願中選則扣 50 分」規則後的實際選上機率。"
            );
            println!(
                "- 把握度依三種情境未四捨五入數值分類（下限 70% 以上為「有把握」、上限 30% 以下為「機會低」，其餘為「不確定」）；顯示數值取最接近的 5%，非零低於 2.5% 顯示 <5，未必中且高於 97.5% 顯示 >95。"
            );
            println!(
                "- 模擬未計入對手的衝堂與退選（無公開資料）；有名額也不代表符合修課資格，請以學校系統為準。"
            );

            let missing = ctx.missing_wishes();
            if !missing.is_empty() {
                let list = missing
                    .iter()
                    .map(|(r, id)| format!("志願 {r} {id}"))
                    .collect::<Vec<_>>()
                    .join("、");
                println!(
                    "- 注意：以下課程查詢失敗，已排除於模擬之外（保留原志願位置，且其後志願不計前一次中選扣分）：{list}"
                );
            }

            if !page.pre_assigned.is_empty() {
                println!("\n【已預排課程（不需志願）】");
                for pre in &page.pre_assigned {
                    if let Some(course) = course_map.get(&pre.course_id) {
                        let node_display = if course.node.trim().is_empty() {
                            "未提供"
                        } else {
                            course.node.trim()
                        };
                        println!(
                            "- {} {} | 節次: {} | 學分: {}",
                            pre.course_id, course.course_name, node_display, course.course_times
                        );
                    } else {
                        println!(
                            "- {} {} | 查詢失敗，未納入衝堂與學分計算",
                            pre.course_id, pre.name
                        );
                    }
                }
            }

            let warnings = ctx.skip_warnings(&eval);
            if !warnings.is_empty() {
                println!("\n【可能被略過的志願】");
                for w in &warnings {
                    println!(
                        "- 志願 {} {} {}：原因「{}」，略過機率區間 {}",
                        w.rank,
                        w.course_id,
                        w.course_name,
                        w.reasons.join("／"),
                        format_skip_range(w.min_skip_prob, w.max_skip_prob)
                    );
                }
            }

            let conflicts = find_conflicts(&page.pre_assigned, &page.wishes, &course_map);
            if !conflicts.is_empty() {
                println!("\n【衝堂檢查】");
                for pair in &conflicts {
                    let explanation = match (&pair.first, &pair.second) {
                        (ConflictItem::PreAssigned { .. }, ConflictItem::Wish { .. }) => {
                            "已預排課程固定存在，該志願與其衝堂而無法同時選上（將略過）"
                        }
                        (ConflictItem::Wish { .. }, ConflictItem::Wish { .. }) => {
                            "若較高志願中選，較低志願將因衝堂而略過"
                        }
                        _ => "兩門已預排課程時段重疊，請以學校系統為準",
                    };
                    println!(
                        "- {} 與 {} 衝堂（共同節次: {}）— {}",
                        pair.first.display_label(),
                        pair.second.display_label(),
                        pair.shared_periods.join(", "),
                        explanation
                    );
                }
            }

            let max_credits = ctx.compute_max_credits();
            println!("\n【學分摘要】");
            println!(
                "各情境平均學分（含已預排 {}）：{} {:.1} / {} {:.1} / {} {:.1}",
                format_credits(ctx.pre_assigned_credits()),
                Scenario::Flat.label(),
                eval.scenarios[0].avg_credits,
                Scenario::Typed.label(),
                eval.scenarios[1].avg_credits,
                Scenario::Rush.label(),
                eval.scenarios[2].avg_credits,
            );
            println!(
                "最大可修學分（不衝堂且符合上限之最佳組合，含已預排）：{} 學分",
                format_credits(max_credits)
            );
            let unparseable = ctx.unparseable_credit_courses();
            if !unparseable.is_empty() {
                println!(
                    "注意：以下課程學分格式無法解析，未計入總和：{}",
                    unparseable.join("、")
                );
            }
            if let Some(note) = credit_limit_note(max_credits, student_identity.as_ref()) {
                println!("{note}");
            }

            let known_count = (0..ctx.num_wishes()).filter(|&i| ctx.is_known(i)).count();
            if page.wishes.len() >= 2 && known_count >= 1 {
                run_order_comparison_ui(&ctx, &page.wishes, &course_map, cli_want, cli_need)?;
            }
        } else {
            let wish_rows = build_wish_rows_no_estimate(&page.wishes, &course_map);
            let mut table = Table::new(&wish_rows);
            table
                .modify(Segment::all(), Alignment::center())
                .with(Style::ascii_rounded())
                .with(Panel::header(format!(
                    "{}學年期 選課志願序分析結果（{}）",
                    semester,
                    phase.label()
                )));
            println!("{table}");

            println!("\n說明：");
            println!("- 「比例機率(%)」是未考慮志願順序的單純比例估算。");

            if !page.pre_assigned.is_empty() {
                println!("\n【已預排課程（不需志願）】");
                for pre in &page.pre_assigned {
                    if let Some(course) = course_map.get(&pre.course_id) {
                        let node_display = if course.node.trim().is_empty() {
                            "未提供"
                        } else {
                            course.node.trim()
                        };
                        println!(
                            "- {} {} | 節次: {} | 學分: {}",
                            pre.course_id, course.course_name, node_display, course.course_times
                        );
                    } else {
                        println!(
                            "- {} {} | 查詢失敗，未納入衝堂與學分計算",
                            pre.course_id, pre.name
                        );
                    }
                }
            }

            let conflicts = find_conflicts(&page.pre_assigned, &page.wishes, &course_map);
            if !conflicts.is_empty() {
                println!("\n【衝堂檢查】");
                for pair in &conflicts {
                    let explanation = match (&pair.first, &pair.second) {
                        (ConflictItem::PreAssigned { .. }, ConflictItem::Wish { .. }) => {
                            "已預排課程固定存在，該志願與其衝堂而無法同時選上（將略過）"
                        }
                        (ConflictItem::Wish { .. }, ConflictItem::Wish { .. }) => {
                            "若較高志願中選，較低志願將因衝堂而略過"
                        }
                        _ => "兩門已預排課程時段重疊，請以學校系統為準",
                    };
                    println!(
                        "- {} 與 {} 衝堂（共同節次: {}）— {}",
                        pair.first.display_label(),
                        pair.second.display_label(),
                        pair.shared_periods.join(", "),
                        explanation
                    );
                }
            }

            let credits = compute_best_case_credits(&page.pre_assigned, &page.wishes, &course_map);
            println!("\n【最佳情況學分試算】");
            println!(
                "依序全部志願皆中選（衝堂略過）並計入已預排課程：共 {} 學分（已預排 {} + 志願 {}）",
                format_credits(credits.total_credits),
                format_credits(credits.pre_assigned_credits),
                format_credits(credits.wish_credits)
            );
            if !credits.skipped_conflicts.is_empty() {
                println!("試算時因衝堂略過：{}", credits.skipped_conflicts.join("、"));
            }
            if !credits.missing_courses.is_empty() {
                println!(
                    "注意：以下課程查詢失敗，未計入學分試算：{}",
                    credits.missing_courses.join("、")
                );
            }
            if !credits.unparseable_credits.is_empty() {
                println!(
                    "注意：以下課程學分格式無法解析，未計入總和：{}",
                    credits.unparseable_credits.join("、")
                );
            }
            if let Some(note) = credit_limit_note(credits.total_credits, student_identity.as_ref())
            {
                println!("{note}");
            }
        }
    } else {
        unsafe_courses.sort_by(|a, b| b.choice_rate.total_cmp(&a.choice_rate));
        safe_courses.sort_by(|a, b| b.choice_rate.total_cmp(&a.choice_rate));

        let mut safe_part_table = Table::new(&safe_courses);
        let mut unsafe_part_table = Table::new(&unsafe_courses);

        if unsafe_courses.iter().all(|c| c.class_room_no.is_empty())
            && safe_courses.iter().all(|c| c.class_room_no.is_empty())
        {
            safe_part_table.with(Remove::column(Columns::one(6)));
            unsafe_part_table.with(Remove::column(Columns::one(6)));
        }

        if !safe_courses.is_empty() {
            let len = unsafe_courses.len() + 1;
            unsafe_part_table
                .with(Concat::vertical(safe_part_table))
                .with(Modify::new(Cell::new(len, 0)).with("以下課程皆會選上，無須考慮位置"))
                .modify((len, 0), Span::column(99));
        }

        unsafe_part_table
            .modify(Segment::all(), Alignment::center())
            .with(Style::ascii_rounded())
            .with(Panel::header(format!(
                "{}學年期 選課志願序分析結果如下",
                semester
            )));

        println!("{}", unsafe_part_table);
    }

    // 等待用戶按Enter後返回主選單
    let _ = read_input("\n按 Enter 鍵返回主選單...");
    Ok(())
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    // 主循環：不斷顯示選單直到用戶選擇退出
    loop {
        let choice = show_main_menu();

        match choice {
            0 => {
                println!("👋 再見！");
                exit(0);
            }
            1 => {
                // 原始選課分析功能
                let file_path = match args.file_path.clone() {
                    Some(path) => path,
                    None => {
                        let path = read_input("\n請輸入 HTML 檔案路徑: ");
                        if path.is_empty() {
                            eprintln!("❌ 未提供檔案路徑");
                            continue; // 返回主選單
                        }
                        path
                    }
                };

                if let Err(e) = run_original_analysis(
                    file_path,
                    args.phase,
                    args.want.as_deref(),
                    args.need.as_deref(),
                )
                .await
                {
                    eprintln!("分析失敗: {e}");
                }
                // 執行完畢後會自動返回主選單
            }
            2 => {
                // 課程監測功能
                if let Err(e) = monitor_courses(args.phase).await {
                    eprintln!("監測失敗: {e}");
                }
                // 執行完畢後會自動返回主選單
            }
            _ => {
                println!("❌ 無效的選項");
                // 繼續循環，不退出
            }
        }
    }
}
