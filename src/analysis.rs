use std::collections::{HashMap, HashSet};

use clap::ValueEnum;
use regex::Regex;
use scraper::{Html, Selector};
use tabled::Tabled;

use crate::model::{Course, CourseDetail, StudentIdentity};

/// Capacity value that represents an unlimited course seat cap in the NTUST API.
pub const UNLIMITED_CAPACITY: i32 = 9999;

/// Selection phase determines which API capacity field applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SelectionPhase {
    /// 舊生初選（使用初選人數上限）
    #[value(name = "pre")]
    Preregistration,
    /// 加退選及新生第一學期初選（使用加退選人數上限）
    #[value(name = "adddrop")]
    AddDrop,
}

impl SelectionPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Preregistration => "初選",
            Self::AddDrop => "加退選／新生第一學期初選",
        }
    }

    pub fn parse_input(input: &str, default: Self) -> Option<Self> {
        let normalized = input.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "" => Some(default),
            "1" | "pre" | "prereg" | "preregistration" | "初選" => Some(Self::Preregistration),
            "2" | "adddrop" | "add-drop" | "add/drop" | "加退選" => Some(Self::AddDrop),
            _ => None,
        }
    }
}

/// Parsed capacity for a single selection phase or PE department limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Capacity {
    Unlimited,
    #[default]
    LimitedZero,
    Limited(i32),
}

impl Capacity {
    pub fn from_raw(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let value = trimmed
            .parse::<i32>()
            .map_err(|_| format!("人數上限格式錯誤: {:?}", trimmed))?;
        if value == UNLIMITED_CAPACITY {
            Ok(Self::Unlimited)
        } else if value == 0 {
            Ok(Self::LimitedZero)
        } else if value > 0 {
            Ok(Self::Limited(value))
        } else {
            Err(format!("人數上限為負數: {value}"))
        }
    }

    pub fn display_string(self) -> String {
        match self {
            Self::Unlimited => "不限".to_string(),
            Self::LimitedZero => "0".to_string(),
            Self::Limited(n) => n.to_string(),
        }
    }

    /// Monitoring vacancy check: unlimited courses always have seats available.
    pub fn is_vacant(self, student_count: i32) -> bool {
        match self {
            Self::Unlimited => true,
            Self::LimitedZero => false,
            Self::Limited(n) => student_count < n,
        }
    }

    /// Analysis certainty check: unlimited or registered count within positive capacity.
    pub fn is_certain(self, student_count: i32) -> bool {
        match self {
            Self::Unlimited => true,
            Self::LimitedZero => false,
            Self::Limited(n) => student_count <= n,
        }
    }

    /// True when applicants exceed a positive finite capacity.
    pub fn is_oversubscribed(self, student_count: i32) -> bool {
        match self {
            Self::Unlimited | Self::LimitedZero => false,
            Self::Limited(n) => student_count > n,
        }
    }
}

pub fn round_digits(num: f32, digits: i32) -> f32 {
    let base = 10.0_f32.powi(digits);
    (num * base).round() / base
}

/// Simple ratio-based choice rate and success rate (ignores wish order).
pub fn compute_simple_rates(student_count: i32, capacity: Capacity) -> (f32, f32) {
    match capacity {
        Capacity::Unlimited => (0.0, 100.0),
        Capacity::LimitedZero => {
            if student_count <= 0 {
                (0.0, 0.0)
            } else {
                (f32::INFINITY, 0.0)
            }
        }
        Capacity::Limited(limit) => {
            let count = student_count.max(0);
            let raw_choice_rate = (count as f32) / (limit as f32);
            let choice_rate = round_digits(raw_choice_rate, 2);
            let success_rate = if count <= limit {
                100.0
            } else if choice_rate > 0.0 {
                round_digits((100.0 / choice_rate).min(100.0), 2)
            } else {
                100.0
            };
            (choice_rate, success_rate)
        }
    }
}

const UNIFORM_6_WEIGHTS: &[f64] = &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
const UNIFORM_4_WEIGHTS: &[f64] = &[1.0, 1.0, 1.0, 1.0];
const FRONT_LOADED_WEIGHTS: &[f64] = &[4.0, 3.0, 2.0, 1.0, 1.0, 1.0];

/// Deterministic wish-order win probability estimates across three rival-rank assumptions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WishEstimate {
    pub uniform_6: f64,
    pub uniform_4: f64,
    pub front_loaded: f64,
    pub min: f64,
    pub max: f64,
}

impl WishEstimate {
    pub fn format_range(self) -> String {
        let low = self.min.round() as i32;
        let high = self.max.round() as i32;
        if low == high {
            format!("{low}")
        } else {
            format!("{low}-{high}")
        }
    }
}

fn log_binom_pmf(ln_fact: &[f64], m: usize, k: usize, p: f64) -> f64 {
    if k > m {
        return f64::NEG_INFINITY;
    }
    if p <= 0.0 {
        return if k == 0 { 0.0 } else { f64::NEG_INFINITY };
    }
    if p >= 1.0 {
        return if k == m { 0.0 } else { f64::NEG_INFINITY };
    }
    ln_fact[m] - ln_fact[k] - ln_fact[m - k]
        + (k as f64) * p.ln()
        + ((m - k) as f64) * (1.0 - p).ln()
}

/// Computes `E[min(1, max(0, cap - L) / (E + 1))]` in percentage (0..=100) using
/// log-factorial binomial probabilities to avoid overflow or NaN for large `n`.
pub fn wish_scenario_probability(
    student_count: i32,
    capacity: Capacity,
    rank: usize,
    weights: &[f64],
) -> f64 {
    let cap = match capacity {
        Capacity::Unlimited => return 100.0,
        Capacity::LimitedZero => return 0.0,
        Capacity::Limited(c) => c,
    };

    if student_count <= cap {
        return 100.0;
    }
    if rank == 0 || weights.is_empty() {
        return 0.0;
    }

    let total_w: f64 = weights.iter().sum();
    if total_w <= 0.0 || !total_w.is_finite() {
        return 0.0;
    }

    let p_l: f64 = weights.iter().take(rank - 1).sum::<f64>() / total_w;
    let p_e: f64 = weights.get(rank - 1).copied().unwrap_or(0.0) / total_w;
    if p_l >= 1.0 - 1e-15 {
        return 0.0;
    }

    let n = (student_count - 1) as usize;
    let cap_usize = cap as usize;
    let p_e_cond = (p_e / (1.0 - p_l)).clamp(0.0, 1.0);

    let mut ln_fact = vec![0.0_f64; n + 1];
    for i in 1..=n {
        ln_fact[i] = ln_fact[i - 1] + (i as f64).ln();
    }

    // Cutoff exp(-50) ~ 1.9e-22 is far below f64 precision relative to 1.0.
    const LOG_CUTOFF: f64 = -50.0;
    let mut prob = 0.0_f64;
    let max_l = n.min(cap_usize - 1);
    for l in 0..=max_l {
        let lp_l = log_binom_pmf(&ln_fact, n, l, p_l);
        if lp_l < LOG_CUTOFF {
            continue;
        }
        let p_l_val = lp_l.exp();
        let rem = (cap_usize - l) as f64;
        let m = n - l;
        let mut inner = 0.0_f64;
        for e in 0..=m {
            let lp_e = log_binom_pmf(&ln_fact, m, e, p_e_cond);
            if lp_e < LOG_CUTOFF {
                continue;
            }
            let win_if_e = (rem / ((e + 1) as f64)).min(1.0);
            inner += lp_e.exp() * win_if_e;
        }
        prob += p_l_val * inner;
    }

    if prob.is_finite() {
        (prob * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    }
}

pub fn estimate_wish_probability(
    student_count: i32,
    capacity: Capacity,
    rank: usize,
) -> WishEstimate {
    let uniform_6 = wish_scenario_probability(student_count, capacity, rank, UNIFORM_6_WEIGHTS);
    let uniform_4 = wish_scenario_probability(student_count, capacity, rank, UNIFORM_4_WEIGHTS);
    let front_loaded =
        wish_scenario_probability(student_count, capacity, rank, FRONT_LOADED_WEIGHTS);
    let min = uniform_6.min(uniform_4).min(front_loaded);
    let max = uniform_6.max(uniform_4).max(front_loaded);
    WishEstimate {
        uniform_6,
        uniform_4,
        front_loaded,
        min,
        max,
    }
}

/// Apply a matching PE per-department limit so applicant count, capacity,
/// display string, and derived rates all reflect the department quota.
pub fn apply_department_limit(
    course: &mut Course,
    dept_limit: &CourseDetail,
) -> Result<(), String> {
    let capacity = Capacity::from_raw(&dept_limit.restrict)
        .map_err(|e| format!("{}: {e}", course.course_id))?;
    course.student_count = dept_limit.persons;
    course.capacity = capacity;
    course.student_limit = capacity.display_string();
    let (choice_rate, success_rate) = compute_simple_rates(dept_limit.persons, capacity);
    course.choice_rate = choice_rate;
    course.success_rate = success_rate;
    Ok(())
}

/// Wish-order course row for tabled display.
#[derive(Tabled)]
pub struct WishCourseRow {
    #[tabled(rename = "志願")]
    pub rank: usize,
    #[tabled(rename = "課程代碼")]
    pub course_id: String,
    #[tabled(rename = "課程名稱")]
    pub course_name: String,
    #[tabled(rename = "上課星期節次")]
    pub node: String,
    #[tabled(rename = "學分")]
    pub course_times: String,
    #[tabled(rename = "選課人數")]
    pub student_count: String,
    #[tabled(rename = "人數上限")]
    pub student_limit: String,
    #[tabled(rename = "比例機率(%)")]
    pub success_rate: String,
    #[tabled(rename = "志願序估計(%)")]
    pub wish_estimate: String,
}

impl WishCourseRow {
    pub fn from_course(rank: usize, course: &Course, show_estimate: bool) -> Self {
        let wish_estimate = if show_estimate {
            estimate_wish_probability(course.student_count, course.capacity, rank).format_range()
        } else {
            String::new()
        };
        let node = if course.node.trim().is_empty() {
            "-".to_string()
        } else {
            course.node.trim().to_string()
        };
        let course_times = if course.course_times.trim().is_empty() {
            "-".to_string()
        } else {
            course.course_times.trim().to_string()
        };
        Self {
            rank,
            course_id: course.course_id.clone(),
            course_name: course.course_name.clone(),
            node,
            course_times,
            student_count: course.student_count.to_string(),
            student_limit: course.student_limit.clone(),
            success_rate: format!("{}", course.success_rate),
            wish_estimate,
        }
    }

    pub fn failed(wish: &WishEntry) -> Self {
        let name = wish.name.trim();
        let course_name = if name.is_empty() {
            "查詢失敗".to_string()
        } else {
            format!("{name}（查詢失敗）")
        };
        Self {
            rank: wish.rank,
            course_id: wish.course_id.clone(),
            course_name,
            node: "-".to_string(),
            course_times: "-".to_string(),
            student_count: "-".to_string(),
            student_limit: "-".to_string(),
            success_rate: "-".to_string(),
            wish_estimate: "-".to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WishEntry {
    pub rank: usize,
    pub course_id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreAssignedEntry {
    pub course_id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedCoursePage {
    pub has_cart_table: bool,
    pub wishes: Vec<WishEntry>,
    pub pre_assigned: Vec<PreAssignedEntry>,
    pub fallback_course_ids: Vec<String>,
}

impl ParsedCoursePage {
    pub fn has_wish_order(&self) -> bool {
        self.has_cart_table && !self.wishes.is_empty()
    }

    /// Unique course IDs to fetch from the course API (wishes plus pre-assigned courses).
    pub fn all_course_ids(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        let mut push = |id: &str| {
            if seen.insert(id.to_string()) {
                ids.push(id.to_string());
            }
        };

        if self.has_wish_order() {
            for wish in &self.wishes {
                push(&wish.course_id);
            }
            for pre in &self.pre_assigned {
                push(&pre.course_id);
            }
        } else {
            for id in &self.fallback_course_ids {
                push(id);
            }
        }
        ids
    }
}

fn course_id_regex() -> Regex {
    Regex::new(r"[A-Z]{2}[G1-9][AB0-9]{3}[01357][0-9]{2}").expect("Regex 模板創建失敗")
}

fn normalize_cell_text(text: impl Iterator<Item = impl AsRef<str>>) -> String {
    text.map(|s| s.as_ref().to_string())
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parse a preprocessed HTML page into wishes, pre-assigned courses, or fallback IDs.
pub fn parse_course_page_html(html: &str) -> ParsedCoursePage {
    let re = course_id_regex();
    let document = Html::parse_document(html);

    let cart_selector = Selector::parse("#cartTable").expect("無法解析選擇器");
    let tr_data_selector = Selector::parse("tr.data").expect("無法解析選擇器");
    let td_selector = Selector::parse("td").expect("無法解析選擇器");
    let determine_selector = Selector::parse("#DetermineTable").expect("無法解析選擇器");
    let row_selector = Selector::parse(".table-row").expect("無法解析選擇器");
    let cell_selector = Selector::parse(".table-cell").expect("無法解析選擇器");

    let mut page = ParsedCoursePage::default();

    if let Some(cart_node) = document.select(&cart_selector).next() {
        page.has_cart_table = true;
        for row in cart_node.select(&tr_data_selector) {
            let cells: Vec<_> = row.select(&td_selector).collect();
            if cells.len() < 2 {
                continue;
            }
            let rank_text = normalize_cell_text(cells[0].text());
            let Ok(rank) = rank_text.parse::<usize>() else {
                continue;
            };
            if rank == 0 {
                continue;
            }
            let code_text = normalize_cell_text(cells[1].text());
            let Some(matched) = re.find(&code_text) else {
                continue;
            };
            let name = cells
                .get(2)
                .map(|c| normalize_cell_text(c.text()))
                .unwrap_or_default();
            page.wishes.push(WishEntry {
                rank,
                course_id: matched.as_str().to_string(),
                name,
            });
        }
        page.wishes.sort_by_key(|w| w.rank);

        if page.wishes.is_empty() {
            let sub_html = cart_node.html();
            page.fallback_course_ids = re
                .find_iter(&sub_html)
                .map(|m| m.as_str().to_string())
                .collect();
        }
    } else {
        page.fallback_course_ids = re.find_iter(html).map(|m| m.as_str().to_string()).collect();
    }

    if let Some(determine_node) = document.select(&determine_selector).next() {
        let mut seen = HashSet::new();
        for row in determine_node.select(&row_selector) {
            let cells: Vec<_> = row.select(&cell_selector).collect();
            let Some(code_cell) = cells.first() else {
                continue;
            };
            let code_text = normalize_cell_text(code_cell.text());
            let Some(matched) = re.find(&code_text) else {
                continue;
            };
            let course_id = matched.as_str().to_string();
            if !seen.insert(course_id.clone()) {
                continue;
            }
            let name = cells
                .get(1)
                .map(|c| normalize_cell_text(c.text()))
                .unwrap_or_default();
            page.pre_assigned.push(PreAssignedEntry { course_id, name });
        }
    }

    page
}

/// Sort key for NTUST period tokens such as "M6", "M10", "WA".
fn period_sort_key(period: &str) -> (u8, u8, u8, String) {
    let mut chars = period.chars();
    let day = match chars.next() {
        Some('M') => 0,
        Some('T') => 1,
        Some('W') => 2,
        Some('R') => 3,
        Some('F') => 4,
        Some('S') => 5,
        Some('U') => 6,
        _ => 7,
    };
    let rest: String = chars.collect();
    if let Ok(num) = rest.parse::<u8>() {
        (day, 0, num, period.to_string())
    } else if rest.len() == 1 {
        let c = rest.as_bytes()[0];
        (day, 1, c, period.to_string())
    } else {
        (day, 2, 0, period.to_string())
    }
}

/// Parse an NTUST `Node` string (e.g. `"M6,R6,R7"`, `"WA"`, `"M10"`) into unique sorted tokens.
pub fn parse_periods(node: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut periods = Vec::new();
    for token in node.split([',', ';', ' ', '\t', '\r', '\n']) {
        let normalized = token.trim().to_ascii_uppercase();
        if !normalized.is_empty() && seen.insert(normalized.clone()) {
            periods.push(normalized);
        }
    }
    periods.sort_by_key(|p| period_sort_key(p));
    periods
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictItem {
    PreAssigned {
        course_id: String,
        course_name: String,
    },
    Wish {
        rank: usize,
        course_id: String,
        course_name: String,
    },
}

impl ConflictItem {
    pub fn display_label(&self) -> String {
        match self {
            Self::PreAssigned {
                course_id,
                course_name,
            } => format!("已預排 {course_id} {course_name}"),
            Self::Wish {
                rank,
                course_id,
                course_name,
            } => format!("志願 {rank} {course_id} {course_name}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictPair {
    pub first: ConflictItem,
    pub second: ConflictItem,
    pub shared_periods: Vec<String>,
}

/// Detect every time-conflicting pair among pre-assigned courses and wishes.
pub fn find_conflicts(
    pre_assigned: &[PreAssignedEntry],
    wishes: &[WishEntry],
    courses: &HashMap<String, &Course>,
) -> Vec<ConflictPair> {
    let mut items: Vec<(ConflictItem, HashSet<String>)> = Vec::new();

    for pre in pre_assigned {
        let Some(course) = courses.get(&pre.course_id) else {
            continue;
        };
        let periods: HashSet<String> = parse_periods(&course.node).into_iter().collect();
        if periods.is_empty() {
            continue;
        }
        items.push((
            ConflictItem::PreAssigned {
                course_id: pre.course_id.clone(),
                course_name: course.course_name.clone(),
            },
            periods,
        ));
    }

    for wish in wishes {
        let Some(course) = courses.get(&wish.course_id) else {
            continue;
        };
        let periods: HashSet<String> = parse_periods(&course.node).into_iter().collect();
        if periods.is_empty() {
            continue;
        }
        items.push((
            ConflictItem::Wish {
                rank: wish.rank,
                course_id: wish.course_id.clone(),
                course_name: course.course_name.clone(),
            },
            periods,
        ));
    }

    let mut pairs = Vec::new();
    for i in 0..items.len() {
        for j in (i + 1)..items.len() {
            let mut shared: Vec<String> = items[i].1.intersection(&items[j].1).cloned().collect();
            if shared.is_empty() {
                continue;
            }
            shared.sort_by_key(|p| period_sort_key(p));
            pairs.push(ConflictPair {
                first: items[i].0.clone(),
                second: items[j].0.clone(),
                shared_periods: shared,
            });
        }
    }
    pairs
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrderAdviceItem {
    pub rank: usize,
    pub course_id: String,
    pub course_name: String,
    pub ahead_of_ranks: Vec<usize>,
}

/// Advise when a certain course (unlimited or count <= capacity) sits ahead of an oversubscribed one.
pub fn find_order_advice(
    wishes: &[WishEntry],
    courses: &HashMap<String, &Course>,
) -> Vec<OrderAdviceItem> {
    let oversubscribed: Vec<usize> = wishes
        .iter()
        .filter_map(|w| {
            let course = courses.get(&w.course_id)?;
            course
                .capacity
                .is_oversubscribed(course.student_count)
                .then_some(w.rank)
        })
        .collect();

    if oversubscribed.is_empty() {
        return Vec::new();
    }

    let mut advice = Vec::new();
    for wish in wishes {
        let Some(course) = courses.get(&wish.course_id) else {
            continue;
        };
        if !course.capacity.is_certain(course.student_count) {
            continue;
        }
        let ahead_of_ranks: Vec<usize> = oversubscribed
            .iter()
            .copied()
            .filter(|&r| r > wish.rank)
            .collect();
        if !ahead_of_ranks.is_empty() {
            advice.push(OrderAdviceItem {
                rank: wish.rank,
                course_id: wish.course_id.clone(),
                course_name: course.course_name.clone(),
                ahead_of_ranks,
            });
        }
    }
    advice
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreditSummary {
    pub pre_assigned_credits: f64,
    pub wish_credits: f64,
    pub total_credits: f64,
    pub skipped_conflicts: Vec<String>,
    pub missing_courses: Vec<String>,
    pub unparseable_credits: Vec<String>,
}

fn parse_credit(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val = trimmed.parse::<f64>().ok()?;
    if val.is_finite() && val >= 0.0 {
        Some(val)
    } else {
        None
    }
}

pub fn format_credits(credits: f64) -> String {
    if (credits - credits.round()).abs() < 1e-6 {
        format!("{:.0}", credits.round())
    } else {
        format!("{credits:.1}")
    }
}

/// Best-case credits if every wish is won in rank order with conflicting ones skipped,
/// combined with pre-assigned courses.
pub fn compute_best_case_credits(
    pre_assigned: &[PreAssignedEntry],
    wishes: &[WishEntry],
    courses: &HashMap<String, &Course>,
) -> CreditSummary {
    let mut occupied: HashSet<String> = HashSet::new();
    let mut pre_assigned_credits = 0.0;
    let mut wish_credits = 0.0;
    let mut skipped_conflicts = Vec::new();
    let mut missing_courses = Vec::new();
    let mut unparseable_credits = Vec::new();

    for pre in pre_assigned {
        let Some(course) = courses.get(&pre.course_id) else {
            missing_courses.push(format!("已預排 {}", pre.course_id));
            continue;
        };
        match parse_credit(&course.course_times) {
            Some(c) => pre_assigned_credits += c,
            None => unparseable_credits.push(pre.course_id.clone()),
        }
        for period in parse_periods(&course.node) {
            occupied.insert(period);
        }
    }

    for wish in wishes {
        let Some(course) = courses.get(&wish.course_id) else {
            missing_courses.push(format!("志願 {} {}", wish.rank, wish.course_id));
            continue;
        };
        let periods = parse_periods(&course.node);
        if periods.iter().any(|p| occupied.contains(p)) {
            skipped_conflicts.push(format!(
                "志願 {} {} {}",
                wish.rank, wish.course_id, course.course_name
            ));
            continue;
        }
        match parse_credit(&course.course_times) {
            Some(c) => wish_credits += c,
            None => unparseable_credits.push(wish.course_id.clone()),
        }
        for period in periods {
            occupied.insert(period);
        }
    }

    CreditSummary {
        pre_assigned_credits,
        wish_credits,
        total_credits: pre_assigned_credits + wish_credits,
        skipped_conflicts,
        missing_courses,
        unparseable_credits,
    }
}

/// Credit limit warning for 四技 一/二/三年級 only; returns `None` when inapplicable or within 16..=25.
pub fn credit_limit_note(total_credits: f64, identity: Option<&StudentIdentity>) -> Option<String> {
    let identity = identity?;
    if identity.program_type.trim() != "四技" {
        return None;
    }
    let grade = identity.grade.trim();
    let is_year_1_to_3 = (grade.contains('一') || grade.contains('二') || grade.contains('三'))
        && !grade.contains('四');
    if !is_year_1_to_3 {
        return None;
    }

    if total_credits < 16.0 - 1e-6 {
        Some(format!(
            "注意：最佳情況總學分 {} 低於四技一至三年級一般下限 16 學分（實際規定以學校為準）。",
            format_credits(total_credits)
        ))
    } else if total_credits > 25.0 + 1e-6 {
        Some(format!(
            "注意：最佳情況總學分 {} 高於四技一至三年級一般上限 25 學分（實際規定以學校為準）。",
            format_credits(total_credits)
        ))
    } else {
        None
    }
}

/// Build the ntfy vacancy notification body while keeping title and delivery rules unchanged.
pub fn format_vacancy_message(course: &Course, notification_number: u32) -> String {
    let node_display = if course.node.trim().is_empty() {
        "未提供"
    } else {
        course.node.trim()
    };
    let mut message = format!(
        "課程名稱: {}\n上課時間: {}\n選課人數: {}/{}\n",
        course.course_name, node_display, course.student_count, course.student_limit,
    );
    let contents = course.contents.trim();
    if !contents.is_empty() {
        message.push_str(&format!("備註: {contents}\n"));
    }
    message.push_str(&format!(
        "\n提醒: 有空缺不代表符合修課資格（可能受班級或系所限制），請以學校系統為準。\n通知次數: {notification_number}/12"
    ));
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::parse_course_rows;
    use serde_json::json;

    fn make_course(
        id: &str,
        name: &str,
        count: i32,
        limit: Capacity,
        node: &str,
        credits: &str,
    ) -> Course {
        let (choice_rate, success_rate) = compute_simple_rates(count, limit);
        Course {
            course_id: id.to_string(),
            student_count: count,
            restrict1: limit.display_string(),
            restrict2: limit.display_string(),
            student_limit: limit.display_string(),
            capacity: limit,
            course_teacher: "測試教師".to_string(),
            course_name: name.to_string(),
            node: node.to_string(),
            class_room_no: String::new(),
            course_times: credits.to_string(),
            contents: String::new(),
            require_option: "選".to_string(),
            all_year: "半".to_string(),
            success_rate,
            choice_rate,
        }
    }

    #[test]
    fn capacity_per_phase_and_unlimited() {
        let rows = vec![json!({
            "CourseNo": "EE3407301",
            "AllStudent": 56,
            "Restrict1": "9999",
            "Restrict2": "55",
            "CourseTeacher": "王小明",
            "CourseName": "測試電路",
            "Node": "M6,R6,R7",
            "ClassRoomNo": "T1-101",
            "CreditPoint": "3.0",
            "Contents": "限本系",
            "RequireOption": "E",
            "AllYear": "H"
        })];

        let pre = parse_course_rows(&rows, "EE3407301", SelectionPhase::Preregistration).unwrap();
        assert_eq!(pre.capacity, Capacity::Unlimited);
        assert_eq!(pre.student_limit, "不限");
        assert_eq!(pre.success_rate, 100.0);
        assert_eq!(pre.choice_rate, 0.0);
        assert!(pre.capacity.is_vacant(56));
        assert!(pre.capacity.is_certain(56));

        let add = parse_course_rows(&rows, "EE3407301", SelectionPhase::AddDrop).unwrap();
        assert_eq!(add.capacity, Capacity::Limited(55));
        assert_eq!(add.student_limit, "55");
        assert_eq!(add.choice_rate, 1.02);
        assert_eq!(add.success_rate, 98.04);
        assert!(!add.capacity.is_vacant(56));
        assert!(!add.capacity.is_certain(56));
    }

    #[test]
    fn null_or_missing_node_and_contents_do_not_crash() {
        let rows = vec![
            json!({
                "CourseNo": "CS1001301",
                "AllStudent": 10,
                "Restrict1": "30",
                "Restrict2": "30",
                "CourseTeacher": "老師A",
                "CourseName": "測試課程",
                "Node": null,
                "ClassRoomNo": null,
                "CreditPoint": "3",
                "Contents": null,
                "RequireOption": "R",
                "AllYear": "H"
            }),
            json!({
                "CourseNo": "CS1001301",
                "AllStudent": 10,
                "Restrict1": "30",
                "Restrict2": "30",
                "CourseTeacher": "老師A",
                "CourseName": "測試課程",
                "CreditPoint": "3",
                "RequireOption": "R",
                "AllYear": "H"
            }),
        ];

        let course =
            parse_course_rows(&rows, "CS1001301", SelectionPhase::Preregistration).unwrap();
        assert_eq!(course.node, "");
        assert_eq!(course.contents, "");
        assert_eq!(course.class_room_no, "");
        assert_eq!(course.success_rate, 100.0);

        let merged_rows = vec![
            json!({
                "CourseNo": "CS1001301",
                "AllStudent": 10,
                "Restrict1": "30",
                "Restrict2": "30",
                "CourseTeacher": "老師A",
                "CourseName": "測試課程",
                "Node": null,
                "CreditPoint": "3",
                "Contents": "",
                "RequireOption": "R",
                "AllYear": "H"
            }),
            json!({
                "CourseNo": "CS1001301",
                "AllStudent": 10,
                "Restrict1": "30",
                "Restrict2": "30",
                "CourseTeacher": "老師A",
                "CourseName": "測試課程",
                "Node": "WA,M10",
                "CreditPoint": "3",
                "Contents": "需先修",
                "RequireOption": "R",
                "AllYear": "H"
            }),
        ];
        let merged =
            parse_course_rows(&merged_rows, "CS1001301", SelectionPhase::Preregistration).unwrap();
        assert_eq!(merged.node, "WA,M10");
        assert_eq!(merged.contents, "需先修");
    }

    #[test]
    fn wish_order_and_pre_assigned_parsing() {
        let html = r#"
        <html><body>
          <div id="DetermineTable">
            <div class="table-row header">
              <div class="table-cell">課碼</div>
              <div class="table-cell">課程名稱</div>
              <div class="table-cell">操作</div>
            </div>
            <div class="table-row">
              <div class="table-cell">CS1001301</div>
              <div class="table-cell">必修程式設計</div>
              <div class="table-cell"><button>退選</button></div>
            </div>
          </div>
          <table id="cartTable">
            <tr class="data">
              <td>2</td><td>EE2002301</td><td>訊號與系統</td><td><button>取消</button></td>
            </tr>
            <tr class="data">
              <td>1</td><td>GE3003301</td><td>通識示例</td><td><button>取消</button></td>
            </tr>
          </table>
        </body></html>
        "#;

        let page = parse_course_page_html(html);
        assert!(page.has_cart_table);
        assert!(page.has_wish_order());
        assert_eq!(
            page.wishes,
            vec![
                WishEntry {
                    rank: 1,
                    course_id: "GE3003301".to_string(),
                    name: "通識示例".to_string(),
                },
                WishEntry {
                    rank: 2,
                    course_id: "EE2002301".to_string(),
                    name: "訊號與系統".to_string(),
                },
            ]
        );
        assert_eq!(
            page.pre_assigned,
            vec![PreAssignedEntry {
                course_id: "CS1001301".to_string(),
                name: "必修程式設計".to_string(),
            }]
        );
        assert_eq!(
            page.all_course_ids(),
            vec!["GE3003301", "EE2002301", "CS1001301"]
        );

        let plain = "<p>CS1001301 EE2002301</p>";
        let plain_page = parse_course_page_html(plain);
        assert!(!plain_page.has_cart_table);
        assert!(!plain_page.has_wish_order());
        assert!(plain_page.pre_assigned.is_empty());
        assert_eq!(plain_page.all_course_ids(), vec!["CS1001301", "EE2002301"]);
    }

    #[test]
    fn wish_estimate_matches_reference_values_and_edge_cases() {
        let cases = [
            (301, 40, 1, [79.0, 53.0, 40.0]),
            (65, 30, 2, [100.0, 81.0, 52.0]),
            (49, 20, 3, [46.0, 1.0, 0.0]),
            (56, 50, 4, [100.0, 57.0, 98.0]),
        ];
        for (count, cap, rank, expected) in cases {
            let est = estimate_wish_probability(count, Capacity::Limited(cap), rank);
            assert!(
                (est.uniform_6 - expected[0]).abs() <= 3.0,
                "count={count} cap={cap} rank={rank} u6={} expected={}",
                est.uniform_6,
                expected[0]
            );
            assert!(
                (est.uniform_4 - expected[1]).abs() <= 3.0,
                "count={count} cap={cap} rank={rank} u4={} expected={}",
                est.uniform_4,
                expected[1]
            );
            assert!(
                (est.front_loaded - expected[2]).abs() <= 3.0,
                "count={count} cap={cap} rank={rank} front={} expected={}",
                est.front_loaded,
                expected[2]
            );
        }

        // Edge cases: count 0, count 1, unlimited, rank > 6, finite zero capacity.
        let zero = estimate_wish_probability(0, Capacity::Limited(10), 1);
        assert_eq!(zero.format_range(), "100");
        let one = estimate_wish_probability(1, Capacity::Limited(10), 5);
        assert_eq!(one.format_range(), "100");
        let unlimited = estimate_wish_probability(500, Capacity::Unlimited, 10);
        assert_eq!(unlimited.format_range(), "100");
        let high_rank = estimate_wish_probability(60, Capacity::Limited(50), 7);
        assert_eq!(high_rank.uniform_6, 0.0);
        assert_eq!(high_rank.uniform_4, 0.0);
        assert_eq!(high_rank.front_loaded, 0.0);
        let cap_zero = estimate_wish_probability(0, Capacity::LimitedZero, 1);
        assert_eq!(cap_zero.format_range(), "0");
    }

    #[test]
    fn conflicts_credits_and_advice() {
        let pre = vec![PreAssignedEntry {
            course_id: "CS1001301".to_string(),
            name: "必修甲".to_string(),
        }];
        let wishes = vec![
            WishEntry {
                rank: 1,
                course_id: "GE1001301".to_string(),
                name: "通識甲".to_string(),
            },
            WishEntry {
                rank: 2,
                course_id: "EE2002301".to_string(),
                name: "選修乙".to_string(),
            },
            WishEntry {
                rank: 3,
                course_id: "EE3003301".to_string(),
                name: "搶手丙".to_string(),
            },
            WishEntry {
                rank: 4,
                course_id: "GE4004301".to_string(),
                name: "撞 pre 課".to_string(),
            },
        ];

        let c_pre = make_course(
            "CS1001301",
            "必修甲",
            40,
            Capacity::Limited(50),
            "M3,M4",
            "3",
        );
        let c_w1 = make_course("GE1001301", "通識甲", 20, Capacity::Unlimited, "W6,WA", "2");
        let c_w2 = make_course(
            "EE2002301",
            "選修乙",
            30,
            Capacity::Limited(40),
            "WA,M10",
            "3",
        );
        let c_w3 = make_course(
            "EE3003301",
            "搶手丙",
            80,
            Capacity::Limited(40),
            "R6,R7",
            "3",
        );
        let c_w4 = make_course(
            "GE4004301",
            "撞 pre 課",
            10,
            Capacity::Limited(40),
            "M4",
            "2",
        );

        let mut map = HashMap::new();
        map.insert("CS1001301".to_string(), &c_pre);
        map.insert("GE1001301".to_string(), &c_w1);
        map.insert("EE2002301".to_string(), &c_w2);
        map.insert("EE3003301".to_string(), &c_w3);
        map.insert("GE4004301".to_string(), &c_w4);

        let conflicts = find_conflicts(&pre, &wishes, &map);
        assert_eq!(conflicts.len(), 2);
        assert_eq!(conflicts[0].shared_periods, vec!["M4"]);
        assert_eq!(conflicts[1].shared_periods, vec!["WA"]);

        let summary = compute_best_case_credits(&pre, &wishes, &map);
        // Pre (3) + W1 (2) + W3 (3) = 8; W2 conflicts with W1, W4 conflicts with Pre.
        assert_eq!(summary.pre_assigned_credits, 3.0);
        assert_eq!(summary.wish_credits, 5.0);
        assert_eq!(summary.total_credits, 8.0);
        assert_eq!(summary.skipped_conflicts.len(), 2);

        let soph = StudentIdentity {
            program_type: "四技".to_string(),
            department: "資訊工程系".to_string(),
            grade: "二年級".to_string(),
        };
        assert!(credit_limit_note(8.0, Some(&soph)).unwrap().contains("16"));
        assert!(credit_limit_note(26.0, Some(&soph)).unwrap().contains("25"));
        assert!(credit_limit_note(20.0, Some(&soph)).is_none());

        let senior = StudentIdentity {
            program_type: "四技".to_string(),
            department: "資訊工程系".to_string(),
            grade: "四年級".to_string(),
        };
        assert!(credit_limit_note(8.0, Some(&senior)).is_none());
        assert!(credit_limit_note(8.0, None).is_none());

        let advice = find_order_advice(&wishes, &map);
        assert_eq!(advice.len(), 2);
        assert_eq!(advice[0].rank, 1);
        assert_eq!(advice[0].ahead_of_ranks, vec![3]);
        assert_eq!(advice[1].rank, 2);
        assert_eq!(advice[1].ahead_of_ranks, vec![3]);
    }

    #[test]
    fn vacancy_message_includes_reminder_and_optional_contents() {
        let mut course = make_course("CS1001301", "測試課", 10, Capacity::Unlimited, "M6", "3");
        let without_contents = format_vacancy_message(&course, 1);
        assert!(without_contents.contains("選課人數: 10/不限"));
        assert!(without_contents.contains("不代表符合修課資格"));
        assert!(!without_contents.contains("備註:"));
        assert!(without_contents.contains("通知次數: 1/12"));

        course.contents = "限資工系二年級".to_string();
        let with_contents = format_vacancy_message(&course, 2);
        assert!(with_contents.contains("備註: 限資工系二年級"));
        assert!(with_contents.contains("通知次數: 2/12"));
    }

    #[test]
    fn phase_input_parsing_uses_expected_defaults() {
        assert_eq!(
            SelectionPhase::parse_input("", SelectionPhase::Preregistration),
            Some(SelectionPhase::Preregistration)
        );
        assert_eq!(
            SelectionPhase::parse_input("", SelectionPhase::AddDrop),
            Some(SelectionPhase::AddDrop)
        );
        assert_eq!(
            SelectionPhase::parse_input("adddrop", SelectionPhase::Preregistration),
            Some(SelectionPhase::AddDrop)
        );
        assert_eq!(
            SelectionPhase::parse_input("pre", SelectionPhase::AddDrop),
            Some(SelectionPhase::Preregistration)
        );
        assert_eq!(
            SelectionPhase::parse_input("invalid", SelectionPhase::AddDrop),
            None
        );
    }

    #[test]
    fn pe_department_limit_overrides_count_capacity_and_estimates() {
        let mut course = make_course(
            "PE1001301",
            "體育示例",
            120,
            Capacity::Unlimited,
            "T3,T4",
            "0",
        );
        let dept_limit = CourseDetail {
            education_code: "4".to_string(),
            department_aliase: "四技資工二".to_string(),
            restrict: "20".to_string(),
            persons: 40,
        };

        apply_department_limit(&mut course, &dept_limit).unwrap();

        assert_eq!(course.student_count, 40);
        assert_eq!(course.capacity, Capacity::Limited(20));
        assert_eq!(course.student_limit, "20");
        assert_eq!(course.choice_rate, 2.0);
        assert_eq!(course.success_rate, 50.0);
        assert!(!course.capacity.is_certain(course.student_count));
        assert!(course.capacity.is_oversubscribed(course.student_count));

        let estimate = estimate_wish_probability(course.student_count, course.capacity, 3);
        assert!(estimate.uniform_6 < 100.0);
        assert!(estimate.uniform_4 < 100.0);
        assert!(estimate.front_loaded < 100.0);
    }

    #[test]
    fn failed_wish_row_keeps_position_and_marks_failure() {
        let wish = WishEntry {
            rank: 2,
            course_id: "EE9999301".to_string(),
            name: "查無示例".to_string(),
        };
        let row = WishCourseRow::failed(&wish);
        assert_eq!(row.rank, 2);
        assert_eq!(row.course_id, "EE9999301");
        assert!(row.course_name.contains("查詢失敗"));
        assert_eq!(row.student_count, "-");
        assert_eq!(row.student_limit, "-");
        assert_eq!(row.success_rate, "-");
        assert_eq!(row.wish_estimate, "-");

        let unnamed = WishEntry {
            rank: 3,
            course_id: "EE8888301".to_string(),
            name: String::new(),
        };
        assert_eq!(WishCourseRow::failed(&unnamed).course_name, "查詢失敗");
    }
}
