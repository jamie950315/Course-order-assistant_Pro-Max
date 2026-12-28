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
const ALL_RANK_1_WEIGHTS: &[f64] = &[1.0];

/// Applicants-to-capacity ratio at which the worst-case all-rank-1 scenario is added.
const CONTESTED_RATIO_THRESHOLD: i32 = 2;

/// Assumed shares of same-rank rivals who won their own immediately preceding wish.
const RIVAL_PREV_WIN_SHARES: &[f64] = &[0.3, 0.7];

/// Confidence label boundaries evaluated against unrounded percentage values.
const HIGH_CONFIDENCE_MIN_PERCENT: f64 = 70.0;
const LOW_CONFIDENCE_MAX_PERCENT: f64 = 30.0;

/// Deterministic wish-order win probability interval across rival-rank assumptions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WishEstimate {
    pub min: f64,
    pub max: f64,
    pub is_certain: bool,
    pub used_all_rank_1: bool,
}

fn format_bound(value: f64, is_certain: bool) -> String {
    if is_certain && value >= 100.0 {
        return "100".to_string();
    }
    if value <= 0.0 {
        return "0".to_string();
    }
    if value < 5.0 {
        return "<5".to_string();
    }
    if value > 95.0 {
        return ">95".to_string();
    }
    let rounded = ((value / 5.0).round() * 5.0) as i32;
    rounded.to_string()
}

impl WishEstimate {
    pub fn label(self) -> &'static str {
        if self.min >= HIGH_CONFIDENCE_MIN_PERCENT {
            "有把握"
        } else if self.max <= LOW_CONFIDENCE_MAX_PERCENT {
            "機會低"
        } else {
            "不確定"
        }
    }

    pub fn format_range(self) -> String {
        let label = self.label();
        if self.is_certain {
            return format!("{label} 100%");
        }
        let low = format_bound(self.min, false);
        let high = format_bound(self.max, false);
        if low == high {
            format!("{label} {low}%")
        } else {
            format!("{label} {low}-{high}%")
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

/// Computes `E[min(1, max(0, cap - L) / (E + 1))]` in percentage (0..=100) for rivals
/// independently classified as ahead (`p_ahead`), tied (`p_tie`), or behind (`1 - p_ahead - p_tie`).
pub fn binomial_win_probability(
    student_count: i32,
    capacity: Capacity,
    p_ahead: f64,
    p_tie: f64,
) -> f64 {
    let cap = match capacity {
        Capacity::Unlimited => return 100.0,
        Capacity::LimitedZero => return 0.0,
        Capacity::Limited(c) => c,
    };

    if student_count <= cap {
        return 100.0;
    }

    let p_ahead = p_ahead.clamp(0.0, 1.0);
    let p_tie = p_tie.clamp(0.0, (1.0 - p_ahead).max(0.0));
    if p_ahead >= 1.0 - 1e-15 {
        return 0.0;
    }

    let n = (student_count - 1) as usize;
    let cap_usize = cap as usize;
    let p_tie_cond = (p_tie / (1.0 - p_ahead)).clamp(0.0, 1.0);

    let mut ln_fact = vec![0.0_f64; n + 1];
    for i in 1..=n {
        ln_fact[i] = ln_fact[i - 1] + (i as f64).ln();
    }

    // Cutoff exp(-50) ~ 1.9e-22 is far below f64 precision relative to 1.0.
    const LOG_CUTOFF: f64 = -50.0;
    let mut prob = 0.0_f64;
    let max_l = n.min(cap_usize - 1);
    for l in 0..=max_l {
        let lp_l = log_binom_pmf(&ln_fact, n, l, p_ahead);
        if lp_l < LOG_CUTOFF {
            continue;
        }
        let p_l_val = lp_l.exp();
        let rem = (cap_usize - l) as f64;
        let m = n - l;
        let inner = if p_tie_cond <= 0.0 {
            // Zero tie probability: E = 0 deterministically and rem >= 1.
            1.0
        } else {
            let mut sum = 0.0_f64;
            for e in 0..=m {
                let lp_e = log_binom_pmf(&ln_fact, m, e, p_tie_cond);
                if lp_e < LOG_CUTOFF {
                    continue;
                }
                let win_if_e = (rem / ((e + 1) as f64)).min(1.0);
                sum += lp_e.exp() * win_if_e;
            }
            sum
        };
        prob += p_l_val * inner;
    }

    if prob.is_finite() {
        (prob * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    }
}

/// Conditional win probability (0..=100) for a single rival-rank distribution, rank,
/// rival preceding-win share `q` (ignored at rank 1), and whether the user won the
/// immediately preceding wish.
pub fn wish_scenario_with_penalty(
    student_count: i32,
    capacity: Capacity,
    rank: usize,
    weights: &[f64],
    rival_prev_win_share: f64,
    won_previous: bool,
) -> f64 {
    if rank == 0 || weights.is_empty() {
        return match capacity {
            Capacity::Unlimited => 100.0,
            Capacity::Limited(c) if student_count <= c => 100.0,
            _ => 0.0,
        };
    }

    let total_w: f64 = weights.iter().sum();
    if total_w <= 0.0 || !total_w.is_finite() {
        return 0.0;
    }

    let pl: f64 = weights.iter().take(rank - 1).sum::<f64>() / total_w;
    let pe: f64 = weights.get(rank - 1).copied().unwrap_or(0.0) / total_w;

    if rank == 1 {
        binomial_win_probability(student_count, capacity, 0.0, pe)
    } else {
        let q = rival_prev_win_share.clamp(0.0, 1.0);
        if won_previous {
            binomial_win_probability(student_count, capacity, pl + pe * (1.0 - q), pe * q)
        } else {
            binomial_win_probability(student_count, capacity, pl, pe * (1.0 - q))
        }
    }
}

/// Evaluates whether a course is contested enough to include the all-rank-1 scenario.
pub fn is_contested_course(student_count: i32, capacity: Capacity) -> bool {
    match capacity {
        Capacity::Limited(cap) => {
            (student_count as i64) >= (CONTESTED_RATIO_THRESHOLD as i64) * (cap as i64)
        }
        Capacity::Unlimited | Capacity::LimitedZero => false,
    }
}

/// Deterministic wish-order estimate over all applicable scenarios, `q` in {0.3, 0.7},
/// and the preceding-wish win probability interval `[lo, hi]` (linear endpoints).
pub fn estimate_wish_probability(
    student_count: i32,
    capacity: Capacity,
    rank: usize,
    prev_win_interval: (f64, f64),
) -> WishEstimate {
    let used_all_rank_1 = is_contested_course(student_count, capacity);
    match capacity {
        Capacity::Unlimited => {
            return WishEstimate {
                min: 100.0,
                max: 100.0,
                is_certain: true,
                used_all_rank_1: false,
            };
        }
        Capacity::Limited(cap) if student_count <= cap => {
            return WishEstimate {
                min: 100.0,
                max: 100.0,
                is_certain: true,
                used_all_rank_1: false,
            };
        }
        Capacity::LimitedZero => {
            return WishEstimate {
                min: 0.0,
                max: 0.0,
                is_certain: false,
                used_all_rank_1: false,
            };
        }
        Capacity::Limited(_) => {}
    }

    let mut scenarios = vec![UNIFORM_6_WEIGHTS, UNIFORM_4_WEIGHTS, FRONT_LOADED_WEIGHTS];
    if used_all_rank_1 {
        scenarios.push(ALL_RANK_1_WEIGHTS);
    }

    let lo_p = prev_win_interval.0.clamp(0.0, 1.0);
    let hi_p = prev_win_interval.1.clamp(lo_p, 1.0);

    let mut min_val = f64::INFINITY;
    let mut max_val = f64::NEG_INFINITY;

    for weights in scenarios {
        if rank == 1 {
            let p = wish_scenario_with_penalty(student_count, capacity, rank, weights, 0.0, false);
            min_val = min_val.min(p);
            max_val = max_val.max(p);
        } else {
            for &q in RIVAL_PREV_WIN_SHARES {
                let p_not =
                    wish_scenario_with_penalty(student_count, capacity, rank, weights, q, false);
                let p_won =
                    wish_scenario_with_penalty(student_count, capacity, rank, weights, q, true);
                for p_prev in [lo_p, hi_p] {
                    let combined = (p_prev * p_won + (1.0 - p_prev) * p_not).clamp(0.0, 100.0);
                    min_val = min_val.min(combined);
                    max_val = max_val.max(combined);
                }
            }
        }
    }

    WishEstimate {
        min: min_val,
        max: max_val,
        is_certain: false,
        used_all_rank_1,
    }
}

fn courses_conflict(a: &Course, b: &Course) -> bool {
    let pa: HashSet<String> = parse_periods(&a.node).into_iter().collect();
    if pa.is_empty() {
        return false;
    }
    parse_periods(&b.node).into_iter().any(|p| pa.contains(&p))
}

/// Computes the `[lo, hi]` interval for whether the user won the immediately preceding wish.
pub fn preceding_win_interval(
    current: &WishEntry,
    current_course: &Course,
    prev: Option<&WishEntry>,
    prev_estimate: Option<WishEstimate>,
    earlier_wishes: &[WishEntry],
    pre_assigned: &[PreAssignedEntry],
    courses: &HashMap<String, &Course>,
) -> (f64, f64) {
    if current.rank <= 1 {
        return (0.0, 0.0);
    }
    let Some(prev) = prev else {
        return (0.0, 1.0);
    };
    if prev.rank + 1 != current.rank {
        return (0.0, 1.0);
    }
    let (Some(prev_course), Some(prev_est)) = (courses.get(&prev.course_id), prev_estimate) else {
        // Preceding course lookup failed.
        return (0.0, 1.0);
    };
    if courses_conflict(prev_course, current_course) {
        // If the preceding course had been won, this wish would be skipped.
        return (0.0, 0.0);
    }

    let (mut lo, hi) = (
        (prev_est.min / 100.0).clamp(0.0, 1.0),
        (prev_est.max / 100.0).clamp(0.0, 1.0),
    );

    let conflicts_earlier = earlier_wishes.iter().any(|w| {
        courses
            .get(&w.course_id)
            .is_some_and(|c| courses_conflict(prev_course, c))
    });
    let conflicts_pre = pre_assigned.iter().any(|p| {
        courses
            .get(&p.course_id)
            .is_some_and(|c| courses_conflict(prev_course, c))
    });
    if conflicts_earlier || conflicts_pre {
        lo = 0.0;
    }

    (lo, hi)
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
    #[tabled(rename = "志願序估計")]
    pub wish_estimate: String,
}

impl WishCourseRow {
    pub fn from_course(rank: usize, course: &Course, estimate: Option<WishEstimate>) -> Self {
        let wish_estimate = estimate.map(WishEstimate::format_range).unwrap_or_default();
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

/// Build wish-order table rows sequentially so each row can use the preceding row's estimate.
pub fn build_wish_rows(
    wishes: &[WishEntry],
    pre_assigned: &[PreAssignedEntry],
    courses: &HashMap<String, &Course>,
    show_estimate: bool,
) -> Vec<WishCourseRow> {
    let mut rows = Vec::with_capacity(wishes.len());
    let mut prev_estimate: Option<WishEstimate> = None;

    for (i, wish) in wishes.iter().enumerate() {
        let Some(course) = courses.get(&wish.course_id) else {
            rows.push(WishCourseRow::failed(wish));
            prev_estimate = None;
            continue;
        };

        let estimate = if show_estimate {
            let prev = if i > 0 { Some(&wishes[i - 1]) } else { None };
            let earlier = if i > 1 { &wishes[..i - 1] } else { &[] };
            let prev_interval = preceding_win_interval(
                wish,
                course,
                prev,
                prev_estimate,
                earlier,
                pre_assigned,
                courses,
            );
            Some(estimate_wish_probability(
                course.student_count,
                course.capacity,
                wish.rank,
                prev_interval,
            ))
        } else {
            None
        };

        rows.push(WishCourseRow::from_course(wish.rank, course, estimate));
        prev_estimate = estimate;
    }

    rows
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
        // Rank 1 has no penalty; check unpenalized reference scenarios and 2x threshold.
        let r1_cases = [
            (301, 40, [79.46, 53.16, 39.87]),
            (302, 40, [79.21, 52.98, 39.74]),
        ];
        for (count, cap, expected) in r1_cases {
            let u6 = wish_scenario_with_penalty(
                count,
                Capacity::Limited(cap),
                1,
                UNIFORM_6_WEIGHTS,
                0.0,
                false,
            );
            let u4 = wish_scenario_with_penalty(
                count,
                Capacity::Limited(cap),
                1,
                UNIFORM_4_WEIGHTS,
                0.0,
                false,
            );
            let front = wish_scenario_with_penalty(
                count,
                Capacity::Limited(cap),
                1,
                FRONT_LOADED_WEIGHTS,
                0.0,
                false,
            );
            assert!((u6 - expected[0]).abs() <= 0.5, "u6={u6}");
            assert!((u4 - expected[1]).abs() <= 0.5, "u4={u4}");
            assert!((front - expected[2]).abs() <= 0.5, "front={front}");
        }

        // Contested course (302 >= 2 * 40) includes all-rank-1 lower bound: 40 / 302 = 13.245%.
        let contested = estimate_wish_probability(302, Capacity::Limited(40), 1, (0.0, 0.0));
        assert!(contested.used_all_rank_1);
        assert!((contested.min - (40.0 / 302.0 * 100.0)).abs() < 1e-6);
        assert_eq!(contested.format_range(), "不確定 15-80%");

        // Just under the 2x threshold (79 < 80) must NOT include the fourth scenario.
        assert!(is_contested_course(80, Capacity::Limited(40)));
        assert!(!is_contested_course(79, Capacity::Limited(40)));
        let under_2x = estimate_wish_probability(79, Capacity::Limited(40), 1, (0.0, 0.0));
        assert!(!under_2x.used_all_rank_1);
        let under_2x_r2 = estimate_wish_probability(79, Capacity::Limited(40), 2, (0.0, 1.0));
        assert!(!under_2x_r2.used_all_rank_1);
        assert!(under_2x_r2.min > 0.0);

        // Edge cases: count 0, count 1, unlimited, rank > 6, finite zero capacity, zero tie.
        let zero = estimate_wish_probability(0, Capacity::Limited(10), 1, (0.0, 0.0));
        assert_eq!(zero.format_range(), "有把握 100%");
        let one = estimate_wish_probability(1, Capacity::Limited(10), 5, (0.0, 1.0));
        assert_eq!(one.format_range(), "有把握 100%");
        let unlimited = estimate_wish_probability(500, Capacity::Unlimited, 10, (1.0, 1.0));
        assert_eq!(unlimited.format_range(), "有把握 100%");
        let high_rank = estimate_wish_probability(60, Capacity::Limited(50), 7, (0.0, 1.0));
        assert_eq!(high_rank.min, 0.0);
        assert_eq!(high_rank.max, 0.0);
        assert_eq!(high_rank.format_range(), "機會低 0%");
        let cap_zero = estimate_wish_probability(0, Capacity::LimitedZero, 1, (0.0, 0.0));
        assert_eq!(cap_zero.format_range(), "機會低 0%");
        // Zero tie probability with ahead = 0.0 must return 100 without NaN.
        assert_eq!(
            binomial_win_probability(10, Capacity::Limited(5), 0.0, 0.0),
            100.0
        );
        // Ahead = 1.0 with zero tie must return 0 without NaN.
        assert_eq!(
            binomial_win_probability(10, Capacity::Limited(5), 1.0, 0.0),
            0.0
        );
    }

    #[test]
    fn penalty_lowers_win_probability_and_matches_exact_enumeration() {
        // Having won the previous wish is strictly worse at rank 2 for an oversubscribed course.
        let p_not =
            wish_scenario_with_penalty(65, Capacity::Limited(30), 2, UNIFORM_4_WEIGHTS, 0.3, false);
        let p_won =
            wish_scenario_with_penalty(65, Capacity::Limited(30), 2, UNIFORM_4_WEIGHTS, 0.3, true);
        assert!(p_won < p_not, "expected p_won ({p_won}) < p_not ({p_not})");

        // Independent exact enumeration for small n = 4 (count = 5, cap = 2, rank = 2).
        let count = 5;
        let cap = 2;
        let weights = UNIFORM_4_WEIGHTS; // pl = 0.25, pe = 0.25, p_behind = 0.50
        let q = 0.3_f64;
        let pl = 0.25_f64;
        let pe = 0.25_f64;

        let exact = |p_ahead: f64, p_tie: f64| -> f64 {
            let p_behind = 1.0 - p_ahead - p_tie;
            let n = (count - 1) as usize;
            let mut total = 0.0;
            // Enumerate all 3^n assignments: 0 = ahead, 1 = tie, 2 = behind.
            for mask in 0..3_usize.pow(n as u32) {
                let mut x = mask;
                let mut ahead = 0_i32;
                let mut tie = 0_i32;
                let mut prob = 1.0;
                for _ in 0..n {
                    match x % 3 {
                        0 => {
                            ahead += 1;
                            prob *= p_ahead;
                        }
                        1 => {
                            tie += 1;
                            prob *= p_tie;
                        }
                        _ => {
                            prob *= p_behind;
                        }
                    }
                    x /= 3;
                }
                let win = if ahead < cap {
                    ((cap - ahead) as f64 / (tie + 1) as f64).min(1.0)
                } else {
                    0.0
                };
                total += prob * win;
            }
            total * 100.0
        };

        let expected_not = exact(pl, pe * (1.0 - q));
        let expected_won = exact(pl + pe * (1.0 - q), pe * q);
        let got_not =
            wish_scenario_with_penalty(count, Capacity::Limited(cap), 2, weights, q, false);
        let got_won =
            wish_scenario_with_penalty(count, Capacity::Limited(cap), 2, weights, q, true);

        assert!(
            (got_not - expected_not).abs() < 1e-9,
            "got_not={got_not} expected={expected_not}"
        );
        assert!(
            (got_won - expected_won).abs() < 1e-9,
            "got_won={got_won} expected={expected_won}"
        );
        assert!(got_won < got_not);
    }

    #[test]
    fn preceding_win_interval_rules_and_sequential_rows() {
        let c_pre = make_course("CS1001301", "預排課", 30, Capacity::Limited(40), "M1", "3");
        let c_w1_unlim = make_course("GE1001301", "不限課", 20, Capacity::Unlimited, "T1", "2");
        let c_w1_conflict_pre =
            make_course("GE1002301", "撞預排", 20, Capacity::Unlimited, "M1", "2");
        let c_w2 = make_course("EE2002301", "超額課", 60, Capacity::Limited(40), "W3", "3");
        let c_w2_conflict_w1 = make_course(
            "EE2003301",
            "撞志願一",
            60,
            Capacity::Limited(40),
            "T1",
            "3",
        );

        let pre = vec![PreAssignedEntry {
            course_id: "CS1001301".to_string(),
            name: "預排課".to_string(),
        }];
        let w1 = WishEntry {
            rank: 1,
            course_id: "GE1001301".to_string(),
            name: "不限課".to_string(),
        };
        let w1_pre_conflict = WishEntry {
            rank: 1,
            course_id: "GE1002301".to_string(),
            name: "撞預排".to_string(),
        };
        let w1_missing = WishEntry {
            rank: 1,
            course_id: "GE9999301".to_string(),
            name: "缺課".to_string(),
        };
        let w2 = WishEntry {
            rank: 2,
            course_id: "EE2002301".to_string(),
            name: "超額課".to_string(),
        };
        let w2_conflict = WishEntry {
            rank: 2,
            course_id: "EE2003301".to_string(),
            name: "撞志願一".to_string(),
        };

        let mut map = HashMap::new();
        map.insert("CS1001301".to_string(), &c_pre);
        map.insert("GE1001301".to_string(), &c_w1_unlim);
        map.insert("GE1002301".to_string(), &c_w1_conflict_pre);
        map.insert("EE2002301".to_string(), &c_w2);
        map.insert("EE2003301".to_string(), &c_w2_conflict_w1);

        let est_certain = estimate_wish_probability(20, Capacity::Unlimited, 1, (0.0, 0.0));

        // Unlimited preceding wish with no conflict -> [1, 1].
        assert_eq!(
            preceding_win_interval(&w2, &c_w2, Some(&w1), Some(est_certain), &[], &pre, &map),
            (1.0, 1.0)
        );
        // Preceding wish conflicts with current -> [0, 0].
        assert_eq!(
            preceding_win_interval(
                &w2_conflict,
                &c_w2_conflict_w1,
                Some(&w1),
                Some(est_certain),
                &[],
                &pre,
                &map
            ),
            (0.0, 0.0)
        );
        // Preceding wish lookup failed -> [0, 1].
        assert_eq!(
            preceding_win_interval(&w2, &c_w2, Some(&w1_missing), None, &[], &pre, &map),
            (0.0, 1.0)
        );
        // Preceding wish conflicts with pre-assigned course -> lo = 0, hi preserved.
        assert_eq!(
            preceding_win_interval(
                &w2,
                &c_w2,
                Some(&w1_pre_conflict),
                Some(est_certain),
                &[],
                &pre,
                &map
            ),
            (0.0, 1.0)
        );

        // build_wish_rows runs sequentially and keeps failed lookup row.
        let rows = build_wish_rows(&[w1, w2_conflict], &pre, &map, true);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].wish_estimate, "有把握 100%");
        assert!(!rows[1].wish_estimate.is_empty());
    }

    #[test]
    fn estimate_label_boundaries_and_rounding() {
        let fmt = |min: f64, max: f64, is_certain: bool| {
            WishEstimate {
                min,
                max,
                is_certain,
                used_all_rank_1: false,
            }
            .format_range()
        };

        assert_eq!(fmt(100.0, 100.0, true), "有把握 100%");
        assert_eq!(fmt(96.0, 99.8, false), "有把握 >95%");
        assert_eq!(fmt(70.0, 92.4, false), "有把握 70-90%");
        // Unrounded classification: 69.9 is 不確定 even though it rounds to 70.
        assert_eq!(fmt(69.9, 80.0, false), "不確定 70-80%");
        assert_eq!(fmt(13.25, 79.21, false), "不確定 15-80%");
        // Unrounded classification: 30.1 is 不確定 even though it rounds to 30.
        assert_eq!(fmt(10.0, 30.1, false), "不確定 10-30%");
        assert_eq!(fmt(10.0, 30.0, false), "機會低 10-30%");
        assert_eq!(fmt(0.09, 4.9, false), "機會低 <5%");
        assert_eq!(fmt(0.0, 2.0, false), "機會低 0-<5%");
        assert_eq!(fmt(0.0, 0.0, false), "機會低 0%");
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

        let estimate =
            estimate_wish_probability(course.student_count, course.capacity, 3, (0.0, 1.0));
        assert!(estimate.max < 100.0);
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
