use std::collections::{HashMap, HashSet};

use rand::{Rng, SeedableRng, rngs::StdRng};
use tabled::Tabled;

use crate::analysis::{
    Capacity, PreAssignedEntry, WishEntry, binomial_win_probability, format_credits,
    is_four_year_1_to_3, is_four_year_student, parse_credit, parse_periods,
};
use crate::model::{Course, StudentIdentity};

pub const DEFAULT_TRIALS: usize = 20_000;
const SIMULATION_SEED: u64 = 0x5EED_C0A1_2026_1228;
pub const RIVAL_PREV_WIN_SHARE: f64 = 0.5;

const HIGH_CONFIDENCE_MIN_PERCENT: f64 = 70.0;
const LOW_CONFIDENCE_MAX_PERCENT: f64 = 30.0;

pub const MAX_CREDITS_YEAR_1_TO_3: f64 = 25.0;
pub const MAX_GE_COURSES_FOUR_YEAR: usize = 3;
pub const MAX_PE_COURSES: usize = 1;

const MAX_IMPROVEMENT_ROUNDS: usize = 5;
const REGRET_TOL_PCT: f64 = 0.02; // 2 percentage points (probability in 0..=1)
const REGRET_TOL_CREDITS: f64 = 0.1;
const SACRIFICE_THRESHOLD_PCT: f64 = 0.10; // 10 percentage points

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CourseKind {
    Defence,
    Pe,
    GeneralEducation,
    Language,
    Department,
}

/// Classify a course for rival-rank scenario assignment. Defence is checked first.
pub fn classify_course_kind(course_id: &str, course_name: &str) -> CourseKind {
    if course_name.contains("全民國防教育") {
        CourseKind::Defence
    } else if course_id.contains("PE") {
        CourseKind::Pe
    } else if course_id.starts_with("GE") || course_id.chars().nth(2) == Some('G') {
        CourseKind::GeneralEducation
    } else if course_id.starts_with("FE") {
        CourseKind::Language
    } else {
        CourseKind::Department
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scenario {
    Flat,
    Typed,
    Rush,
}

impl Scenario {
    pub const ALL: [Scenario; 3] = [Scenario::Flat, Scenario::Typed, Scenario::Rush];

    pub fn index(self) -> usize {
        match self {
            Scenario::Flat => 0,
            Scenario::Typed => 1,
            Scenario::Rush => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Scenario::Flat => "分散",
            Scenario::Typed => "依類型",
            Scenario::Rush => "搶課",
        }
    }

    pub fn rival_rank_range(self, kind: CourseKind) -> (usize, usize) {
        match (kind, self) {
            (CourseKind::Language | CourseKind::GeneralEducation, Scenario::Flat) => (1, 6),
            (CourseKind::Language | CourseKind::GeneralEducation, Scenario::Typed) => (1, 3),
            (CourseKind::Language | CourseKind::GeneralEducation, Scenario::Rush) => (1, 2),
            (CourseKind::Department, Scenario::Flat) => (1, 6),
            (CourseKind::Department, Scenario::Typed) => (3, 8),
            (CourseKind::Department, Scenario::Rush) => (1, 6),
            (CourseKind::Defence, Scenario::Flat) => (1, 6),
            (CourseKind::Defence, Scenario::Typed) => (1, 6),
            (CourseKind::Defence, Scenario::Rush) => (1, 3),
            (CourseKind::Pe, _) => (1, 6),
        }
    }
}

/// Conditional win probability (0..=1) for a course at a given wish rank,
/// preceding-win flag, and rival-rank scenario.
pub fn single_wish_win_probability(
    student_count: i32,
    capacity: Capacity,
    kind: CourseKind,
    rank: usize,
    won_previous: bool,
    scenario: Scenario,
) -> f64 {
    match capacity {
        Capacity::Unlimited => return 1.0,
        Capacity::Limited(c) if student_count <= c => return 1.0,
        Capacity::LimitedZero => return 0.0,
        Capacity::Limited(_) => {}
    }

    if rank == 0 {
        return 0.0;
    }

    let (a, b) = scenario.rival_rank_range(kind);
    let len = (b - a + 1) as f64;
    let f = if (a..=b).contains(&rank) {
        1.0 / len
    } else {
        0.0
    };
    let pl = if rank <= a {
        0.0
    } else if rank > b {
        1.0
    } else {
        (rank - a) as f64 / len
    };

    let (ahead, tie) = if rank == 1 {
        (pl, f)
    } else if won_previous {
        (pl + f * RIVAL_PREV_WIN_SHARE, f * RIVAL_PREV_WIN_SHARE)
    } else {
        (pl, f * RIVAL_PREV_WIN_SHARE)
    };

    (binomial_win_probability(student_count, capacity, ahead, tie) / 100.0).clamp(0.0, 1.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StudentLimits {
    /// Credit cap in tenths (e.g. 250 = 25.0 credits), avoiding floating-point drift.
    pub max_credits_tenths: Option<i32>,
    pub max_ge: Option<usize>,
    pub max_pe: usize,
}

impl StudentLimits {
    pub fn from_identity(identity: Option<&StudentIdentity>) -> Self {
        let max_credits_tenths =
            is_four_year_1_to_3(identity).then_some((MAX_CREDITS_YEAR_1_TO_3 * 10.0) as i32);
        let max_ge = is_four_year_student(identity).then_some(MAX_GE_COURSES_FOUR_YEAR);
        Self {
            max_credits_tenths,
            max_ge,
            max_pe: MAX_PE_COURSES,
        }
    }
}

fn credits_to_tenths(raw: &str) -> Option<i32> {
    parse_credit(raw).map(|c| (c * 10.0).round() as i32)
}

/// Bitmask representation of periods; supports up to 128 distinct periods in a wish list.
struct PeriodEncoder {
    map: HashMap<String, u8>,
    next_bit: u8,
}

impl PeriodEncoder {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            next_bit: 0,
        }
    }

    fn encode(&mut self, node: &str) -> (u128, Vec<String>) {
        let mut mask = 0_u128;
        let mut overflow = Vec::new();
        for period in parse_periods(node) {
            if let Some(&bit) = self.map.get(&period) {
                mask |= 1_u128 << bit;
            } else if self.next_bit < 128 {
                let bit = self.next_bit;
                self.next_bit += 1;
                self.map.insert(period, bit);
                mask |= 1_u128 << bit;
            } else {
                overflow.push(period);
            }
        }
        (mask, overflow)
    }
}

#[derive(Clone, Debug)]
struct SimCourse {
    course_id: String,
    course_name: String,
    node: String,
    credits_raw: String,
    credits_tenths: i32,
    credits_unparseable: bool,
    student_count: i32,
    student_limit: String,
    capacity: Capacity,
    simple_success_rate: f32,
    kind: CourseKind,
    period_mask: u128,
    overflow_periods: Vec<String>,
    known: bool,
}

impl SimCourse {
    fn conflicts_with_mask(&self, mask: u128) -> bool {
        (self.period_mask & mask) != 0
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WishScenarioResult {
    pub win_prob: f64,
    pub reach_prob: f64,
    pub skip_conflict_prob: f64,
    pub skip_credit_prob: f64,
    pub skip_ge_prob: f64,
    pub skip_pe_prob: f64,
    pub wins: usize,
    pub structurally_impossible: bool,
}

impl WishScenarioResult {
    pub fn total_skip_prob(self) -> f64 {
        self.skip_conflict_prob + self.skip_credit_prob + self.skip_ge_prob + self.skip_pe_prob
    }
}

#[derive(Clone, Debug)]
pub struct ScenarioEval {
    pub wish_results: Vec<WishScenarioResult>,
    pub fav_prob: f64,
    pub need_prob: f64,
    pub avg_credits: f64,
}

#[derive(Clone, Debug)]
pub struct OrderEval {
    /// Order as indices into `SimulationContext::wishes`.
    pub order: Vec<usize>,
    pub scenarios: [ScenarioEval; 3],
}

pub struct SimulationContext {
    wishes: Vec<SimCourse>,
    pre_assigned_mask: u128,
    pre_assigned_overflow: HashSet<String>,
    pre_assigned_credits_tenths: i32,
    pre_assigned_ge: usize,
    pre_assigned_pe: usize,
    limits: StudentLimits,
    trials: usize,
    /// Precomputed probability table:
    /// `probs[((scenario * num_courses + ci) * num_ranks + (rank - 1)) * 2 + prev]`
    probs: Vec<f64>,
    /// Paired uniforms: `uniforms[trial * num_courses + ci]`
    uniforms: Vec<f64>,
    num_courses: usize,
    has_overflow_periods: bool,
}

impl SimulationContext {
    pub fn new(
        wishes: &[WishEntry],
        pre_assigned: &[PreAssignedEntry],
        courses: &HashMap<String, &Course>,
        identity: Option<&StudentIdentity>,
        trials: usize,
    ) -> Self {
        let limits = StudentLimits::from_identity(identity);
        let mut encoder = PeriodEncoder::new();

        let mut pre_mask = 0_u128;
        let mut pre_overflow = HashSet::new();
        let mut pre_credits = 0_i32;
        let mut pre_ge = 0_usize;
        let mut pre_pe = 0_usize;
        let mut has_overflow = false;

        for pre in pre_assigned {
            let Some(course) = courses.get(&pre.course_id) else {
                continue;
            };
            let (mask, overflow) = encoder.encode(&course.node);
            pre_mask |= mask;
            if !overflow.is_empty() {
                has_overflow = true;
                for p in overflow {
                    pre_overflow.insert(p);
                }
            }
            if let Some(c) = credits_to_tenths(&course.course_times) {
                pre_credits += c;
            }
            match classify_course_kind(&course.course_id, &course.course_name) {
                CourseKind::GeneralEducation => pre_ge += 1,
                CourseKind::Pe => pre_pe += 1,
                _ => {}
            }
        }

        let mut sim_wishes = Vec::with_capacity(wishes.len());
        for wish in wishes {
            if let Some(course) = courses.get(&wish.course_id) {
                let (mask, overflow) = encoder.encode(&course.node);
                if !overflow.is_empty() {
                    has_overflow = true;
                }
                let parsed_credits = credits_to_tenths(&course.course_times);
                sim_wishes.push(SimCourse {
                    course_id: wish.course_id.clone(),
                    course_name: course.course_name.clone(),
                    node: course.node.trim().to_string(),
                    credits_raw: course.course_times.trim().to_string(),
                    credits_tenths: parsed_credits.unwrap_or(0),
                    credits_unparseable: parsed_credits.is_none(),
                    student_count: course.student_count,
                    student_limit: course.student_limit.clone(),
                    capacity: course.capacity,
                    simple_success_rate: course.success_rate,
                    kind: classify_course_kind(&course.course_id, &course.course_name),
                    period_mask: mask,
                    overflow_periods: overflow,
                    known: true,
                });
            } else {
                sim_wishes.push(SimCourse {
                    course_id: wish.course_id.clone(),
                    course_name: wish.name.trim().to_string(),
                    node: String::new(),
                    credits_raw: String::new(),
                    credits_tenths: 0,
                    credits_unparseable: false,
                    student_count: 0,
                    student_limit: String::new(),
                    capacity: Capacity::LimitedZero,
                    simple_success_rate: 0.0,
                    kind: classify_course_kind(&wish.course_id, &wish.name),
                    period_mask: 0,
                    overflow_periods: Vec::new(),
                    known: false,
                });
            }
        }

        let num_courses = sim_wishes.len();
        let num_ranks = num_courses;
        let mut probs = vec![0.0_f64; 3 * num_courses * num_ranks * 2];
        for scenario in Scenario::ALL {
            let s = scenario.index();
            for (ci, c) in sim_wishes.iter().enumerate() {
                if !c.known {
                    continue;
                }
                for rank in 1..=num_ranks {
                    for prev in [false, true] {
                        let idx = ((s * num_courses + ci) * num_ranks + (rank - 1)) * 2
                            + usize::from(prev);
                        probs[idx] = single_wish_win_probability(
                            c.student_count,
                            c.capacity,
                            c.kind,
                            rank,
                            prev,
                            scenario,
                        );
                    }
                }
            }
        }

        let mut rng = StdRng::seed_from_u64(SIMULATION_SEED);
        let mut uniforms = Vec::with_capacity(trials * num_courses);
        for _ in 0..(trials * num_courses) {
            uniforms.push(rng.random::<f64>());
        }

        Self {
            wishes: sim_wishes,
            pre_assigned_mask: pre_mask,
            pre_assigned_overflow: pre_overflow,
            pre_assigned_credits_tenths: pre_credits,
            pre_assigned_ge: pre_ge,
            pre_assigned_pe: pre_pe,
            limits,
            trials,
            probs,
            uniforms,
            num_courses,
            has_overflow_periods: has_overflow,
        }
    }

    pub fn num_wishes(&self) -> usize {
        self.num_courses
    }

    pub fn course_id(&self, idx: usize) -> &str {
        &self.wishes[idx].course_id
    }

    pub fn course_name(&self, idx: usize) -> &str {
        &self.wishes[idx].course_name
    }

    pub fn is_known(&self, idx: usize) -> bool {
        self.wishes[idx].known
    }

    pub fn index_of(&self, course_id: &str) -> Option<usize> {
        let target = course_id.trim().to_ascii_uppercase();
        self.wishes
            .iter()
            .position(|c| c.course_id.eq_ignore_ascii_case(&target))
    }

    pub fn missing_wishes(&self) -> Vec<(usize, String)> {
        self.wishes
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.known)
            .map(|(i, c)| (i + 1, c.course_id.clone()))
            .collect()
    }

    pub fn pre_assigned_credits(&self) -> f64 {
        self.pre_assigned_credits_tenths as f64 / 10.0
    }

    fn prob(&self, s: usize, ci: usize, rank_idx: usize, prev: bool) -> f64 {
        let idx =
            ((s * self.num_courses + ci) * self.num_courses + rank_idx) * 2 + usize::from(prev);
        self.probs[idx]
    }

    fn mark_impossible(&self, order: &[usize], s: usize) -> Vec<bool> {
        let mut impossible = vec![false; order.len()];
        let mut definite_mask = self.pre_assigned_mask;
        let mut definite_overflow = self.pre_assigned_overflow.clone();
        let mut possible_credits = self.pre_assigned_credits_tenths;
        let mut definite_credits = self.pre_assigned_credits_tenths;
        let mut possible_ge = self.pre_assigned_ge;
        let mut definite_ge = self.pre_assigned_ge;
        let mut possible_pe = self.pre_assigned_pe;
        let mut definite_pe = self.pre_assigned_pe;
        let mut possible_mask = self.pre_assigned_mask;
        let mut possible_overflow = self.pre_assigned_overflow.clone();

        for (rank_idx, &ci) in order.iter().enumerate() {
            let c = &self.wishes[ci];
            if !c.known {
                impossible[rank_idx] = true;
                continue;
            }
            let definite_conflict = c.conflicts_with_mask(definite_mask)
                || (self.has_overflow_periods
                    && c.overflow_periods
                        .iter()
                        .any(|p| definite_overflow.contains(p)));
            let definite_credit_full = self
                .limits
                .max_credits_tenths
                .is_some_and(|max| definite_credits + c.credits_tenths > max);
            let definite_ge_full = c.kind == CourseKind::GeneralEducation
                && self.limits.max_ge.is_some_and(|max| definite_ge >= max);
            let definite_pe_full = c.kind == CourseKind::Pe && definite_pe >= self.limits.max_pe;

            let p_false = self.prob(s, ci, rank_idx, false);
            let p_true = self.prob(s, ci, rank_idx, true);
            let zero_prob = p_false <= 0.0 && p_true <= 0.0;

            if definite_conflict
                || definite_credit_full
                || definite_ge_full
                || definite_pe_full
                || zero_prob
            {
                impossible[rank_idx] = true;
                continue;
            }

            // A wish is definitely won only when it has probability 1 in both prev states
            // and cannot be blocked by any earlier uncertain wish.
            let possible_conflict = c.conflicts_with_mask(possible_mask)
                || (self.has_overflow_periods
                    && c.overflow_periods
                        .iter()
                        .any(|p| possible_overflow.contains(p)));
            let possible_credit_full = self
                .limits
                .max_credits_tenths
                .is_some_and(|max| possible_credits + c.credits_tenths > max);
            let possible_ge_full = c.kind == CourseKind::GeneralEducation
                && self.limits.max_ge.is_some_and(|max| possible_ge >= max);
            let possible_pe_full = c.kind == CourseKind::Pe && possible_pe >= self.limits.max_pe;

            let always_win = p_false >= 1.0 && p_true >= 1.0;
            if always_win
                && !possible_conflict
                && !possible_credit_full
                && !possible_ge_full
                && !possible_pe_full
            {
                definite_mask |= c.period_mask;
                if self.has_overflow_periods {
                    for p in &c.overflow_periods {
                        definite_overflow.insert(p.clone());
                    }
                }
                definite_credits += c.credits_tenths;
                if c.kind == CourseKind::GeneralEducation {
                    definite_ge += 1;
                } else if c.kind == CourseKind::Pe {
                    definite_pe += 1;
                }
            }

            possible_mask |= c.period_mask;
            if self.has_overflow_periods {
                for p in &c.overflow_periods {
                    possible_overflow.insert(p.clone());
                }
            }
            possible_credits += c.credits_tenths;
            if c.kind == CourseKind::GeneralEducation {
                possible_ge += 1;
            } else if c.kind == CourseKind::Pe {
                possible_pe += 1;
            }
        }

        impossible
    }

    /// Fast metrics-only evaluation for candidate comparison (exact same paired simulation).
    fn evaluate_order_metrics(
        &self,
        order: &[usize],
        favourite: Option<usize>,
        need_flags: &[bool],
    ) -> [(f64, f64, f64); 3] {
        if self.has_overflow_periods {
            let eval = self.evaluate_order_inner(order, favourite, need_flags);
            return [0, 1, 2].map(|s| {
                (
                    eval.scenarios[s].fav_prob,
                    eval.scenarios[s].need_prob,
                    eval.scenarios[s].avg_credits,
                )
            });
        }

        #[derive(Clone, Copy)]
        struct FastWish {
            ci: usize,
            period_mask: u128,
            credits_tenths: i32,
            is_ge: bool,
            is_pe: bool,
            is_fav: bool,
            is_need: bool,
            p_false: f64,
            p_true: f64,
        }

        let k = order.len();
        let num_c = self.num_courses;
        let max_credits = self.limits.max_credits_tenths.unwrap_or(i32::MAX);
        let max_ge = self.limits.max_ge.unwrap_or(usize::MAX);
        let max_pe = self.limits.max_pe;
        let inv_t = if self.trials > 0 {
            1.0 / (self.trials as f64)
        } else {
            0.0
        };

        let mut fast: Vec<FastWish> = Vec::with_capacity(k);
        let mut results = [(0.0, 0.0, 0.0); 3];

        for scenario in Scenario::ALL {
            let s = scenario.index();
            fast.clear();
            for (rank_idx, &ci) in order.iter().enumerate() {
                let c = &self.wishes[ci];
                fast.push(FastWish {
                    ci,
                    period_mask: c.period_mask,
                    credits_tenths: c.credits_tenths,
                    is_ge: c.kind == CourseKind::GeneralEducation,
                    is_pe: c.kind == CourseKind::Pe,
                    is_fav: favourite == Some(ci),
                    is_need: need_flags[ci],
                    p_false: if c.known {
                        self.prob(s, ci, rank_idx, false)
                    } else {
                        -1.0
                    },
                    p_true: if c.known {
                        self.prob(s, ci, rank_idx, true)
                    } else {
                        -1.0
                    },
                });
            }

            let mut fav_wins = 0_usize;
            let mut need_wins = 0_usize;
            let mut total_credits_tenths = 0_i64;

            for row in self.uniforms.chunks_exact(num_c) {
                let mut occ_mask = self.pre_assigned_mask;
                let mut credits = self.pre_assigned_credits_tenths;
                let mut ge_count = self.pre_assigned_ge;
                let mut pe_count = self.pre_assigned_pe;
                let mut prev = false;
                let mut won_fav = false;
                let mut won_need = false;

                for fw in &fast {
                    let p = if prev { fw.p_true } else { fw.p_false };
                    if p <= 0.0
                        || (fw.period_mask & occ_mask) != 0
                        || credits + fw.credits_tenths > max_credits
                        || (fw.is_ge && ge_count >= max_ge)
                        || (fw.is_pe && pe_count >= max_pe)
                    {
                        prev = false;
                        continue;
                    }
                    if row[fw.ci] < p {
                        prev = true;
                        occ_mask |= fw.period_mask;
                        credits += fw.credits_tenths;
                        ge_count += usize::from(fw.is_ge);
                        pe_count += usize::from(fw.is_pe);
                        won_fav |= fw.is_fav;
                        won_need |= fw.is_need;
                    } else {
                        prev = false;
                    }
                }

                fav_wins += usize::from(won_fav);
                need_wins += usize::from(won_need);
                total_credits_tenths += i64::from(credits);
            }

            results[s] = (
                (fav_wins as f64) * inv_t,
                (need_wins as f64) * inv_t,
                (total_credits_tenths as f64) * inv_t / 10.0,
            );
        }

        results
    }

    pub fn evaluate_order(
        &self,
        order: &[usize],
        favourite: Option<usize>,
        needed: &[usize],
    ) -> OrderEval {
        let mut need_flags = vec![false; self.num_courses];
        for &idx in needed {
            if idx < self.num_courses {
                need_flags[idx] = true;
            }
        }
        self.evaluate_order_inner(order, favourite, &need_flags)
    }

    fn evaluate_order_inner(
        &self,
        order: &[usize],
        favourite: Option<usize>,
        need_flags: &[bool],
    ) -> OrderEval {
        let scenarios = Scenario::ALL.map(|scenario| {
            let s = scenario.index();
            let k = order.len();
            let mut wins = vec![0_usize; k];
            let mut reached = vec![0_usize; k];
            let mut skip_conflict = vec![0_usize; k];
            let mut skip_credit = vec![0_usize; k];
            let mut skip_ge = vec![0_usize; k];
            let mut skip_pe = vec![0_usize; k];
            let mut fav_wins = 0_usize;
            let mut need_wins = 0_usize;
            let mut total_credits_tenths = 0_i64;
            let impossible = self.mark_impossible(order, s);

            // Fast path when no wish exceeds the 128-bit period encoder.
            let mut overflow_occ: HashSet<String> = HashSet::new();

            for t in 0..self.trials {
                let mut occ_mask = self.pre_assigned_mask;
                if self.has_overflow_periods {
                    overflow_occ.clone_from(&self.pre_assigned_overflow);
                }
                let mut credits = self.pre_assigned_credits_tenths;
                let mut ge_count = self.pre_assigned_ge;
                let mut pe_count = self.pre_assigned_pe;
                let mut prev = false;
                let mut won_fav = false;
                let mut won_need = false;
                let base_u = t * self.num_courses;

                for (rank_idx, &ci) in order.iter().enumerate() {
                    let c = &self.wishes[ci];
                    if !c.known {
                        prev = false;
                        continue;
                    }

                    let conflict = c.conflicts_with_mask(occ_mask)
                        || (self.has_overflow_periods
                            && c.overflow_periods.iter().any(|p| overflow_occ.contains(p)));
                    if conflict {
                        skip_conflict[rank_idx] += 1;
                        prev = false;
                        continue;
                    }
                    if self
                        .limits
                        .max_credits_tenths
                        .is_some_and(|max| credits + c.credits_tenths > max)
                    {
                        skip_credit[rank_idx] += 1;
                        prev = false;
                        continue;
                    }
                    if c.kind == CourseKind::GeneralEducation
                        && self.limits.max_ge.is_some_and(|max| ge_count >= max)
                    {
                        skip_ge[rank_idx] += 1;
                        prev = false;
                        continue;
                    }
                    if c.kind == CourseKind::Pe && pe_count >= self.limits.max_pe {
                        skip_pe[rank_idx] += 1;
                        prev = false;
                        continue;
                    }

                    reached[rank_idx] += 1;
                    let p = self.prob(s, ci, rank_idx, prev);
                    let won = self.uniforms[base_u + ci] < p;
                    if won {
                        prev = true;
                        wins[rank_idx] += 1;
                        occ_mask |= c.period_mask;
                        if self.has_overflow_periods {
                            for p in &c.overflow_periods {
                                overflow_occ.insert(p.clone());
                            }
                        }
                        credits += c.credits_tenths;
                        if c.kind == CourseKind::GeneralEducation {
                            ge_count += 1;
                        } else if c.kind == CourseKind::Pe {
                            pe_count += 1;
                        }
                        if favourite == Some(ci) {
                            won_fav = true;
                        }
                        if need_flags[ci] {
                            won_need = true;
                        }
                    } else {
                        prev = false;
                    }
                }

                if won_fav {
                    fav_wins += 1;
                }
                if won_need {
                    need_wins += 1;
                }
                total_credits_tenths += i64::from(credits);
            }

            let inv_t = if self.trials > 0 {
                1.0 / (self.trials as f64)
            } else {
                0.0
            };
            let wish_results = (0..k)
                .map(|r| WishScenarioResult {
                    win_prob: (wins[r] as f64) * inv_t,
                    reach_prob: (reached[r] as f64) * inv_t,
                    skip_conflict_prob: (skip_conflict[r] as f64) * inv_t,
                    skip_credit_prob: (skip_credit[r] as f64) * inv_t,
                    skip_ge_prob: (skip_ge[r] as f64) * inv_t,
                    skip_pe_prob: (skip_pe[r] as f64) * inv_t,
                    wins: wins[r],
                    structurally_impossible: impossible[r],
                })
                .collect();

            ScenarioEval {
                wish_results,
                fav_prob: (fav_wins as f64) * inv_t,
                need_prob: (need_wins as f64) * inv_t,
                avg_credits: (total_credits_tenths as f64) * inv_t / 10.0,
            }
        });

        OrderEval {
            order: order.to_vec(),
            scenarios,
        }
    }

    /// Exact maximum achievable credits over non-conflicting subsets respecting student limits.
    pub fn compute_max_credits(&self) -> f64 {
        if self
            .limits
            .max_credits_tenths
            .is_some_and(|max| self.pre_assigned_credits_tenths >= max)
        {
            return self.pre_assigned_credits();
        }

        let mut candidates: Vec<&SimCourse> =
            self.wishes
                .iter()
                .filter(|c| {
                    if !c.known || c.credits_tenths <= 0 {
                        return false;
                    }
                    if c.conflicts_with_mask(self.pre_assigned_mask)
                        || (self.has_overflow_periods
                            && c.overflow_periods
                                .iter()
                                .any(|p| self.pre_assigned_overflow.contains(p)))
                    {
                        return false;
                    }
                    if self.limits.max_credits_tenths.is_some_and(|max| {
                        self.pre_assigned_credits_tenths + c.credits_tenths > max
                    }) {
                        return false;
                    }
                    if c.kind == CourseKind::GeneralEducation
                        && self
                            .limits
                            .max_ge
                            .is_some_and(|max| self.pre_assigned_ge >= max)
                    {
                        return false;
                    }
                    if c.kind == CourseKind::Pe && self.pre_assigned_pe >= self.limits.max_pe {
                        return false;
                    }
                    true
                })
                .collect();

        // Sort descending by credits so strong solutions are found immediately for pruning.
        candidates.sort_by_key(|b| std::cmp::Reverse(b.credits_tenths));

        let n = candidates.len();
        let mut suffix = vec![0_i32; n + 1];
        for i in (0..n).rev() {
            suffix[i] = suffix[i + 1] + candidates[i].credits_tenths;
        }

        let mut best = self.pre_assigned_credits_tenths;
        let max_cap = self.limits.max_credits_tenths;
        let max_ge = self.limits.max_ge;
        let max_pe = self.limits.max_pe;

        struct SearchState<'a> {
            candidates: &'a [&'a SimCourse],
            suffix: &'a [i32],
            max_cap: Option<i32>,
            max_ge: Option<usize>,
            max_pe: usize,
            has_overflow: bool,
            best: i32,
        }

        impl SearchState<'_> {
            fn dfs(
                &mut self,
                idx: usize,
                occ_mask: u128,
                overflow_occ: &mut HashSet<String>,
                credits: i32,
                ge: usize,
                pe: usize,
            ) {
                if credits > self.best {
                    self.best = credits;
                }
                if self.max_cap.is_some_and(|m| self.best == m) {
                    return;
                }
                if idx == self.candidates.len() {
                    return;
                }
                // Fast optimistic suffix bound.
                let mut ub = credits + self.suffix[idx];
                if let Some(m) = self.max_cap {
                    ub = ub.min(m);
                }
                if ub <= self.best {
                    return;
                }

                // Tighter bound: ignore remaining courses incompatible with current state.
                let mut feasible_rem = 0_i32;
                let mut ge_rem = 0_i32;
                let mut pe_rem = 0_i32;
                for c in &self.candidates[idx..] {
                    if c.conflicts_with_mask(occ_mask)
                        || (self.has_overflow
                            && c.overflow_periods.iter().any(|p| overflow_occ.contains(p)))
                    {
                        continue;
                    }
                    if self.max_cap.is_some_and(|m| credits + c.credits_tenths > m) {
                        continue;
                    }
                    if c.kind == CourseKind::GeneralEducation
                        && self.max_ge.is_some_and(|m| ge >= m)
                    {
                        continue;
                    }
                    if c.kind == CourseKind::Pe && pe >= self.max_pe {
                        continue;
                    }
                    if c.kind == CourseKind::GeneralEducation && self.max_ge.is_some() {
                        ge_rem = ge_rem.max(c.credits_tenths);
                    } else if c.kind == CourseKind::Pe {
                        pe_rem = pe_rem.max(c.credits_tenths);
                    } else {
                        feasible_rem += c.credits_tenths;
                    }
                }
                let mut tight_ub = credits + feasible_rem;
                if let Some(m) = self.max_ge {
                    tight_ub += (m.saturating_sub(ge) as i32) * ge_rem;
                }
                if self.max_pe > pe {
                    tight_ub += ((self.max_pe - pe) as i32) * pe_rem;
                }
                if let Some(m) = self.max_cap {
                    tight_ub = tight_ub.min(m);
                }
                if tight_ub <= self.best {
                    return;
                }

                let c = self.candidates[idx];
                let can_take = !c.conflicts_with_mask(occ_mask)
                    && (!self.has_overflow
                        || !c.overflow_periods.iter().any(|p| overflow_occ.contains(p)))
                    && self.max_cap.is_none_or(|m| credits + c.credits_tenths <= m)
                    && (c.kind != CourseKind::GeneralEducation
                        || self.max_ge.is_none_or(|m| ge < m))
                    && (c.kind != CourseKind::Pe || pe < self.max_pe);

                if can_take {
                    let mut inserted = Vec::new();
                    if self.has_overflow {
                        for p in &c.overflow_periods {
                            if overflow_occ.insert(p.clone()) {
                                inserted.push(p.clone());
                            }
                        }
                    }
                    let next_ge = ge + usize::from(c.kind == CourseKind::GeneralEducation);
                    let next_pe = pe + usize::from(c.kind == CourseKind::Pe);
                    self.dfs(
                        idx + 1,
                        occ_mask | c.period_mask,
                        overflow_occ,
                        credits + c.credits_tenths,
                        next_ge,
                        next_pe,
                    );
                    for p in inserted {
                        overflow_occ.remove(&p);
                    }
                }

                self.dfs(idx + 1, occ_mask, overflow_occ, credits, ge, pe);
            }
        }

        let mut overflow_occ = self.pre_assigned_overflow.clone();
        let mut state = SearchState {
            candidates: &candidates,
            suffix: &suffix,
            max_cap,
            max_ge,
            max_pe,
            has_overflow: self.has_overflow_periods,
            best,
        };
        state.dfs(
            0,
            self.pre_assigned_mask,
            &mut overflow_occ,
            self.pre_assigned_credits_tenths,
            self.pre_assigned_ge,
            self.pre_assigned_pe,
        );
        best = state.best;
        best as f64 / 10.0
    }

    pub fn format_wish_rows(&self, eval: &OrderEval) -> Vec<WishSimRow> {
        eval.order
            .iter()
            .enumerate()
            .map(|(rank_idx, &ci)| {
                let c = &self.wishes[ci];
                if !c.known {
                    let name = if c.course_name.is_empty() {
                        "查詢失敗".to_string()
                    } else {
                        format!("{}（查詢失敗）", c.course_name)
                    };
                    return WishSimRow {
                        rank: rank_idx + 1,
                        course_id: c.course_id.clone(),
                        course_name: name,
                        node: "-".to_string(),
                        credits: "-".to_string(),
                        student_count: "-".to_string(),
                        student_limit: "-".to_string(),
                        simple_rate: "-".to_string(),
                        flat_pct: "-".to_string(),
                        typed_pct: "-".to_string(),
                        rush_pct: "-".to_string(),
                        confidence: "-".to_string(),
                    };
                }

                let r_flat = eval.scenarios[0].wish_results[rank_idx];
                let r_typed = eval.scenarios[1].wish_results[rank_idx];
                let r_rush = eval.scenarios[2].wish_results[rank_idx];
                let min_pct = r_flat.win_prob.min(r_typed.win_prob).min(r_rush.win_prob) * 100.0;
                let max_pct = r_flat.win_prob.max(r_typed.win_prob).max(r_rush.win_prob) * 100.0;

                WishSimRow {
                    rank: rank_idx + 1,
                    course_id: c.course_id.clone(),
                    course_name: c.course_name.clone(),
                    node: if c.node.is_empty() {
                        "-".to_string()
                    } else {
                        c.node.clone()
                    },
                    credits: if c.credits_raw.is_empty() {
                        "-".to_string()
                    } else {
                        format_credits(c.credits_tenths as f64 / 10.0)
                    },
                    student_count: c.student_count.to_string(),
                    student_limit: c.student_limit.clone(),
                    simple_rate: format!("{}", c.simple_success_rate),
                    flat_pct: format_scenario_pct(
                        r_flat.wins,
                        self.trials,
                        r_flat.structurally_impossible,
                    ),
                    typed_pct: format_scenario_pct(
                        r_typed.wins,
                        self.trials,
                        r_typed.structurally_impossible,
                    ),
                    rush_pct: format_scenario_pct(
                        r_rush.wins,
                        self.trials,
                        r_rush.structurally_impossible,
                    ),
                    confidence: confidence_label(min_pct, max_pct).to_string(),
                }
            })
            .collect()
    }

    pub fn skip_warnings(&self, eval: &OrderEval) -> Vec<SkipWarning> {
        let mut warnings = Vec::new();
        for (rank_idx, &ci) in eval.order.iter().enumerate() {
            let c = &self.wishes[ci];
            if !c.known {
                continue;
            }
            let probs = &eval.scenarios;
            let total_min = probs
                .iter()
                .map(|s| s.wish_results[rank_idx].total_skip_prob())
                .fold(f64::INFINITY, f64::min);
            let total_max = probs
                .iter()
                .map(|s| s.wish_results[rank_idx].total_skip_prob())
                .fold(f64::NEG_INFINITY, f64::max);
            if total_max <= 0.0 {
                continue;
            }

            let mut reasons = Vec::new();
            if probs
                .iter()
                .any(|s| s.wish_results[rank_idx].skip_conflict_prob > 0.0)
            {
                reasons.push("衝堂");
            }
            if probs
                .iter()
                .any(|s| s.wish_results[rank_idx].skip_credit_prob > 0.0)
            {
                reasons.push("超過學分上限");
            }
            if probs
                .iter()
                .any(|s| s.wish_results[rank_idx].skip_ge_prob > 0.0)
            {
                reasons.push("超過通識上限");
            }
            if probs
                .iter()
                .any(|s| s.wish_results[rank_idx].skip_pe_prob > 0.0)
            {
                reasons.push("體育已修得");
            }

            warnings.push(SkipWarning {
                rank: rank_idx + 1,
                course_id: c.course_id.clone(),
                course_name: c.course_name.clone(),
                reasons,
                min_skip_prob: total_min,
                max_skip_prob: total_max,
            });
        }
        warnings
    }

    pub fn unparseable_credit_courses(&self) -> Vec<String> {
        self.wishes
            .iter()
            .filter(|c| c.known && c.credits_unparseable)
            .map(|c| c.course_id.clone())
            .collect()
    }
}

#[derive(Clone, Debug)]
pub struct SkipWarning {
    pub rank: usize,
    pub course_id: String,
    pub course_name: String,
    pub reasons: Vec<&'static str>,
    pub min_skip_prob: f64,
    pub max_skip_prob: f64,
}

#[derive(Tabled)]
pub struct WishSimRow {
    #[tabled(rename = "志願")]
    pub rank: usize,
    #[tabled(rename = "課程代碼")]
    pub course_id: String,
    #[tabled(rename = "課程名稱")]
    pub course_name: String,
    #[tabled(rename = "上課星期節次")]
    pub node: String,
    #[tabled(rename = "學分")]
    pub credits: String,
    #[tabled(rename = "選課人數")]
    pub student_count: String,
    #[tabled(rename = "人數上限")]
    pub student_limit: String,
    #[tabled(rename = "比例機率(%)")]
    pub simple_rate: String,
    #[tabled(rename = "分散(%)")]
    pub flat_pct: String,
    #[tabled(rename = "依類型(%)")]
    pub typed_pct: String,
    #[tabled(rename = "搶課(%)")]
    pub rush_pct: String,
    #[tabled(rename = "把握")]
    pub confidence: String,
}

/// Format an actual simulated win probability rounded to the nearest 5 without clamping.
pub fn format_scenario_pct(wins: usize, trials: usize, structurally_impossible: bool) -> String {
    if trials == 0 {
        return "0".to_string();
    }
    if wins == trials {
        return "100".to_string();
    }
    if wins == 0 {
        return if structurally_impossible {
            "0".to_string()
        } else {
            "<5".to_string()
        };
    }
    let pct = (wins as f64) * 100.0 / (trials as f64);
    let rounded = ((pct / 5.0).round() * 5.0) as i32;
    if rounded == 0 {
        "<5".to_string()
    } else if rounded == 100 {
        ">95".to_string()
    } else {
        rounded.to_string()
    }
}

pub fn format_skip_range(min_prob: f64, max_prob: f64) -> String {
    let fmt = |p: f64| -> String {
        if p <= 0.0 {
            "0".to_string()
        } else if p >= 1.0 {
            "100".to_string()
        } else {
            let pct = p * 100.0;
            let rounded = ((pct / 5.0).round() * 5.0) as i32;
            if rounded == 0 {
                "<5".to_string()
            } else if rounded == 100 {
                ">95".to_string()
            } else {
                rounded.to_string()
            }
        }
    };
    let low = fmt(min_prob);
    let high = fmt(max_prob);
    if low == high {
        format!("{low}%")
    } else {
        format!("{low}-{high}%")
    }
}

pub fn confidence_label(min_pct: f64, max_pct: f64) -> &'static str {
    if min_pct >= HIGH_CONFIDENCE_MIN_PERCENT {
        "有把握"
    } else if max_pct <= LOW_CONFIDENCE_MAX_PERCENT {
        "機會低"
    } else {
        "不確定"
    }
}

/// Generate the base order plus every single-wish move (includes adjacent swaps and promotions).
pub fn generate_single_move_neighbors(order: &[usize]) -> Vec<Vec<usize>> {
    let n = order.len();
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    if seen.insert(order.to_vec()) {
        result.push(order.to_vec());
    }
    for from in 0..n {
        for to in 0..n {
            if from == to {
                continue;
            }
            let mut next = order.to_vec();
            let item = next.remove(from);
            next.insert(to, item);
            if seen.insert(next.clone()) {
                result.push(next);
            }
        }
    }
    result
}

#[derive(Clone, Debug)]
pub struct SacrificeItem {
    pub course_id: String,
    pub course_name: String,
    pub drops: Vec<(&'static str, f64, f64)>,
}

#[derive(Clone, Debug)]
pub struct OrderComparisonResult {
    pub original: OrderEval,
    pub best: OrderEval,
    pub kept_original: bool,
    pub has_needed: bool,
    pub sacrifices: Vec<SacrificeItem>,
}

struct CandidateMetrics {
    order: Vec<usize>,
    /// `(fav_prob, need_prob, avg_credits)` for `[Flat, Typed, Rush]`.
    scenarios: [(f64, f64, f64); 3],
}

fn filter_by_minimax_regret(
    candidates: &[usize],
    evals: &[CandidateMetrics],
    tol: f64,
    metric: impl Fn((f64, f64, f64)) -> f64,
) -> Vec<usize> {
    if candidates.len() <= 1 {
        return candidates.to_vec();
    }
    let mut best_per_scenario = [f64::NEG_INFINITY; 3];
    for &idx in candidates {
        for (s, best_val) in best_per_scenario.iter_mut().enumerate() {
            *best_val = best_val.max(metric(evals[idx].scenarios[s]));
        }
    }
    let regrets: Vec<f64> = candidates
        .iter()
        .map(|&idx| {
            (0..3)
                .map(|s| best_per_scenario[s] - metric(evals[idx].scenarios[s]))
                .fold(0.0_f64, f64::max)
        })
        .collect();
    let min_regret = regrets.iter().copied().fold(f64::INFINITY, f64::min);
    candidates
        .iter()
        .zip(regrets.iter())
        .filter(|&(_, &r)| r <= min_regret + tol + 1e-12)
        .map(|(&idx, _)| idx)
        .collect()
}

fn moved_count(a: &[usize], b: &[usize]) -> usize {
    a.iter().zip(b.iter()).filter(|(x, y)| x != y).count()
}

fn select_best_candidate(
    evals: &[CandidateMetrics],
    original_order: &[usize],
    has_needed: bool,
) -> usize {
    let mut survivors: Vec<usize> = (0..evals.len()).collect();

    // 1. P(favourite)
    survivors = filter_by_minimax_regret(&survivors, evals, REGRET_TOL_PCT, |m| m.0);
    // 2. P(at least one needed) if specified
    if has_needed {
        survivors = filter_by_minimax_regret(&survivors, evals, REGRET_TOL_PCT, |m| m.1);
    }
    // 3. Average credits
    survivors = filter_by_minimax_regret(&survivors, evals, REGRET_TOL_CREDITS, |m| m.2);

    // Tie-breakers: prefer original order, then fewest moved positions.
    if let Some(&orig_idx) = survivors
        .iter()
        .find(|&&i| evals[i].order == original_order)
    {
        return orig_idx;
    }
    survivors
        .into_iter()
        .min_by_key(|&i| (moved_count(&evals[i].order, original_order), i))
        .unwrap_or(0)
}

fn wish_win_prob_by_course(eval: &OrderEval, course_idx: usize, s: usize) -> f64 {
    eval.order
        .iter()
        .position(|&ci| ci == course_idx)
        .map(|rank_idx| eval.scenarios[s].wish_results[rank_idx].win_prob)
        .unwrap_or(0.0)
}

/// Compare wish orders using iterative single-move search (at most 5 rounds)
/// with lexicographic minimax regret over the union of all candidates seen so far.
pub fn compare_wish_orders(
    ctx: &SimulationContext,
    favourite: usize,
    needed: &[usize],
) -> OrderComparisonResult {
    let original_order: Vec<usize> = (0..ctx.num_wishes()).collect();
    let has_needed = !needed.is_empty();
    let mut need_flags = vec![false; ctx.num_wishes()];
    for &idx in needed {
        if idx < ctx.num_wishes() {
            need_flags[idx] = true;
        }
    }

    let mut seen_map: HashMap<Vec<usize>, usize> = HashMap::new();
    let mut evals: Vec<CandidateMetrics> = Vec::new();

    let ensure_eval = |seen_map: &mut HashMap<Vec<usize>, usize>,
                       evals: &mut Vec<CandidateMetrics>,
                       order: Vec<usize>|
     -> usize {
        if let Some(&idx) = seen_map.get(&order) {
            return idx;
        }
        let scenarios = ctx.evaluate_order_metrics(&order, Some(favourite), &need_flags);
        let idx = evals.len();
        evals.push(CandidateMetrics {
            order: order.clone(),
            scenarios,
        });
        seen_map.insert(order, idx);
        idx
    };

    let orig_idx = ensure_eval(&mut seen_map, &mut evals, original_order.clone());
    let mut anchor_idx = orig_idx;

    for _round in 0..MAX_IMPROVEMENT_ROUNDS {
        let anchor_order = evals[anchor_idx].order.clone();
        for cand in generate_single_move_neighbors(&anchor_order) {
            ensure_eval(&mut seen_map, &mut evals, cand);
        }
        let best_idx = select_best_candidate(&evals, &original_order, has_needed);
        if best_idx == anchor_idx {
            break;
        }
        anchor_idx = best_idx;
    }

    let original = ctx.evaluate_order(&evals[orig_idx].order, Some(favourite), needed);
    let best = if anchor_idx == orig_idx {
        original.clone()
    } else {
        ctx.evaluate_order(&evals[anchor_idx].order, Some(favourite), needed)
    };
    let kept_original = best.order == original.order;

    let mut sacrifices = Vec::new();
    if !kept_original {
        for ci in 0..ctx.num_wishes() {
            if !ctx.is_known(ci) {
                continue;
            }
            let mut drops = Vec::new();
            for scenario in Scenario::ALL {
                let s = scenario.index();
                let from = wish_win_prob_by_course(&original, ci, s);
                let to = wish_win_prob_by_course(&best, ci, s);
                if from - to >= SACRIFICE_THRESHOLD_PCT - 1e-12 {
                    drops.push((scenario.label(), from * 100.0, to * 100.0));
                }
            }
            if !drops.is_empty() {
                sacrifices.push(SacrificeItem {
                    course_id: ctx.course_id(ci).to_string(),
                    course_name: ctx.course_name(ci).to_string(),
                    drops,
                });
            }
        }
    }

    OrderComparisonResult {
        original,
        best,
        kept_original,
        has_needed,
        sacrifices,
    }
}

/// Validate a `--want` course code against the wish list.
pub fn resolve_want_code(
    input: &str,
    wishes: &[WishEntry],
    courses: &HashMap<String, &Course>,
) -> Result<usize, String> {
    let trimmed = input.trim().to_ascii_uppercase();
    let Some(pos) = wishes
        .iter()
        .position(|w| w.course_id.eq_ignore_ascii_case(&trimmed))
    else {
        return Err(format!("課程代碼 {trimmed} 不在志願清單中"));
    };
    if !courses.contains_key(&wishes[pos].course_id) {
        return Err(format!(
            "課程代碼 {trimmed} 查詢失敗，已排除於模擬之外，請改選其他課程"
        ));
    }
    Ok(pos)
}

/// Validate comma-separated `--need` course codes against the wish list.
pub fn resolve_need_codes(
    input: &str,
    wishes: &[WishEntry],
    courses: &HashMap<String, &Course>,
) -> Result<Vec<usize>, String> {
    let mut indices = Vec::new();
    let mut seen = HashSet::new();
    for raw in input.split(',') {
        let trimmed = raw.trim().to_ascii_uppercase();
        if trimmed.is_empty() {
            continue;
        }
        let Some(pos) = wishes
            .iter()
            .position(|w| w.course_id.eq_ignore_ascii_case(&trimmed))
        else {
            return Err(format!("課程代碼 {trimmed} 不在志願清單中"));
        };
        if !courses.contains_key(&wishes[pos].course_id) {
            return Err(format!(
                "課程代碼 {trimmed} 查詢失敗，已排除於模擬之外，請改選其他課程"
            ));
        }
        if seen.insert(pos) {
            indices.push(pos);
        }
    }
    Ok(indices)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::compute_simple_rates;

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

    fn four_year_sophomore() -> StudentIdentity {
        StudentIdentity {
            program_type: "四技".to_string(),
            department: "電機工程系".to_string(),
            grade: "二年級".to_string(),
        }
    }

    fn reference_fixture() -> (Vec<WishEntry>, Vec<PreAssignedEntry>, Vec<Course>) {
        let pre = vec![PreAssignedEntry {
            course_id: "EE1001301".to_string(),
            name: "預排課".to_string(),
        }];
        let courses = vec![
            make_course("EE1001301", "預排課", 10, Capacity::Unlimited, "", "2"),
            make_course(
                "FE1471701",
                "英語一",
                305,
                Capacity::Limited(40),
                "R8,R9",
                "2",
            ),
            make_course(
                "DTG004301",
                "設計通識",
                80,
                Capacity::Limited(50),
                "T6,T7,T8",
                "3",
            ),
            make_course(
                "EE3418701",
                "系選甲",
                48,
                Capacity::Limited(20),
                "M6,R6,R7",
                "3",
            ),
            make_course(
                "EE3005301",
                "系選乙",
                59,
                Capacity::Limited(50),
                "T2,W6,W7",
                "3",
            ),
            make_course(
                "FE2141701",
                "英語二",
                66,
                Capacity::Limited(30),
                "R9,R10",
                "2",
            ),
            make_course(
                "TC2004701",
                "全民國防教育一",
                216,
                Capacity::Limited(60),
                "T9,T10",
                "0",
            ),
            make_course(
                "TC2002701",
                "全民國防教育二",
                277,
                Capacity::Limited(60),
                "R9,R10",
                "0",
            ),
            make_course(
                "EE3407301",
                "資料結構",
                58,
                Capacity::Unlimited,
                "M3,M4,W3",
                "3",
            ),
        ];
        let wishes = courses[1..]
            .iter()
            .enumerate()
            .map(|(i, c)| WishEntry {
                rank: i + 1,
                course_id: c.course_id.clone(),
                name: c.course_name.clone(),
            })
            .collect();
        (wishes, pre, courses)
    }

    fn as_map(courses: &[Course]) -> HashMap<String, &Course> {
        courses.iter().map(|c| (c.course_id.clone(), c)).collect()
    }

    fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
        assert!(
            (actual - expected).abs() <= tol,
            "{label}: actual={actual:.2}, expected={expected:.2} (tol={tol})"
        );
    }

    #[test]
    fn reference_values_listed_and_moved_fe214() {
        let (wishes, pre, courses) = reference_fixture();
        let map = as_map(&courses);
        let id = four_year_sophomore();
        let ctx = SimulationContext::new(&wishes, &pre, &map, Some(&id), DEFAULT_TRIALS);

        let listed: Vec<usize> = (0..8).collect();
        let eval_listed = ctx.evaluate_order(&listed, Some(0), &[0, 4]);
        let expected_listed = [
            // (FE1471, any FE, DTG, EE341, EE300, avg_credits)
            (78.0, 78.0, 100.0, 29.0, 100.0, 13.4), // 分散
            (39.0, 39.0, 89.0, 100.0, 100.0, 14.4), // 依類型
            (26.0, 26.0, 37.0, 55.0, 100.0, 11.3),  // 搶課
        ];
        for (s, exp) in expected_listed.iter().enumerate() {
            let sc = &eval_listed.scenarios[s];
            let name = Scenario::ALL[s].label();
            assert_close(
                sc.wish_results[0].win_prob * 100.0,
                exp.0,
                1.5,
                &format!("listed {name} FE1471"),
            );
            assert_close(
                sc.need_prob * 100.0,
                exp.1,
                1.5,
                &format!("listed {name} anyFE"),
            );
            assert_close(
                sc.wish_results[1].win_prob * 100.0,
                exp.2,
                1.5,
                &format!("listed {name} DTG"),
            );
            assert_close(
                sc.wish_results[2].win_prob * 100.0,
                exp.3,
                1.5,
                &format!("listed {name} EE341"),
            );
            assert_close(
                sc.wish_results[3].win_prob * 100.0,
                exp.4,
                1.5,
                &format!("listed {name} EE300"),
            );
            assert_close(
                sc.avg_credits,
                exp.5,
                0.1,
                &format!("listed {name} credits"),
            );
        }

        // FE2141701 (idx 4) moved to 2nd position.
        let moved = vec![0, 4, 1, 2, 3, 5, 6, 7];
        let eval_moved = ctx.evaluate_order(&moved, Some(0), &[0, 4]);
        let expected_moved = [
            (78.0, 100.0, 100.0, 0.0, 99.0, 13.0), // 分散
            (39.0, 81.0, 2.0, 100.0, 100.0, 12.7), // 依類型
            (26.0, 29.0, 0.0, 5.0, 99.0, 8.7),     // 搶課
        ];
        for (s, exp) in expected_moved.iter().enumerate() {
            let sc = &eval_moved.scenarios[s];
            let name = Scenario::ALL[s].label();
            assert_close(
                sc.wish_results[0].win_prob * 100.0,
                exp.0,
                1.5,
                &format!("moved {name} FE1471"),
            );
            assert_close(
                sc.need_prob * 100.0,
                exp.1,
                1.5,
                &format!("moved {name} anyFE"),
            );
            assert_close(
                sc.wish_results[2].win_prob * 100.0,
                exp.2,
                1.5,
                &format!("moved {name} DTG"),
            );
            assert_close(
                sc.wish_results[3].win_prob * 100.0,
                exp.3,
                1.5,
                &format!("moved {name} EE341"),
            );
            assert_close(
                sc.wish_results[4].win_prob * 100.0,
                exp.4,
                1.5,
                &format!("moved {name} EE300"),
            );
            assert_close(sc.avg_credits, exp.5, 0.1, &format!("moved {name} credits"));
        }
    }

    #[test]
    fn course_type_classification_and_penalty() {
        assert_eq!(
            classify_course_kind("TC2004701", "全民國防教育"),
            CourseKind::Defence
        );
        assert_eq!(
            classify_course_kind("GE9999301", "全民國防教育（軍訓）"),
            CourseKind::Defence
        );
        assert_eq!(classify_course_kind("PE1001301", "體育"), CourseKind::Pe);
        assert_eq!(
            classify_course_kind("GE1001301", "通識"),
            CourseKind::GeneralEducation
        );
        assert_eq!(
            classify_course_kind("DTG004301", "設計"),
            CourseKind::GeneralEducation
        );
        assert_eq!(
            classify_course_kind("TCG001301", "通識"),
            CourseKind::GeneralEducation
        );
        assert_eq!(
            classify_course_kind("FE1471701", "英語"),
            CourseKind::Language
        );
        assert_eq!(
            classify_course_kind("EE3418701", "電機"),
            CourseKind::Department
        );

        let p_no_prev = single_wish_win_probability(
            65,
            Capacity::Limited(30),
            CourseKind::Language,
            2,
            false,
            Scenario::Typed,
        );
        let p_prev = single_wish_win_probability(
            65,
            Capacity::Limited(30),
            CourseKind::Language,
            2,
            true,
            Scenario::Typed,
        );
        assert!(
            p_prev < p_no_prev,
            "expected -50 penalty to lower probability: {p_prev} < {p_no_prev}"
        );
    }

    #[test]
    fn conflicts_limits_and_structurally_impossible_rules() {
        let id = four_year_sophomore();
        let pre = vec![PreAssignedEntry {
            course_id: "CS1001301".to_string(),
            name: "預排課".to_string(),
        }];
        let courses = vec![
            make_course("CS1001301", "預排課", 10, Capacity::Unlimited, "M1", "22"),
            make_course("EE1001301", "不限甲", 20, Capacity::Unlimited, "T1", "3"),
            make_course("EE1002301", "撞不限甲", 20, Capacity::Unlimited, "T1", "0"),
            make_course("EE1003301", "撞預排", 20, Capacity::Unlimited, "M1", "0"),
            make_course("EE1004301", "超學分", 20, Capacity::Unlimited, "W1", "1"),
        ];
        let wishes: Vec<WishEntry> = courses[1..]
            .iter()
            .enumerate()
            .map(|(i, c)| WishEntry {
                rank: i + 1,
                course_id: c.course_id.clone(),
                name: c.course_name.clone(),
            })
            .collect();
        let map = as_map(&courses);
        let ctx = SimulationContext::new(&wishes, &pre, &map, Some(&id), 200);
        let eval = ctx.evaluate_order(&[0, 1, 2, 3], Some(0), &[]);
        let rows = ctx.format_wish_rows(&eval);
        assert_eq!(rows[0].flat_pct, "100");
        assert_eq!(rows[1].flat_pct, "0"); // conflicts with unlimited earlier wish
        assert_eq!(rows[2].flat_pct, "0"); // conflicts with pre-assigned
        assert_eq!(rows[3].flat_pct, "0"); // 22 + 3 + 1 > 25
        assert_eq!(ctx.compute_max_credits(), 25.0);

        // GE quota (3 for 四技) and PE once.
        let ge_pe_courses = vec![
            make_course("GE1001301", "通識一", 10, Capacity::Unlimited, "M1", "2"),
            make_course("GE1002301", "通識二", 10, Capacity::Unlimited, "M2", "2"),
            make_course("GE1003301", "通識三", 10, Capacity::Unlimited, "M3", "2"),
            make_course("GE1004301", "通識四", 10, Capacity::Unlimited, "M4", "2"),
            make_course("PE1001301", "體育一", 10, Capacity::Unlimited, "T1", "0"),
            make_course("PE1002301", "體育二", 10, Capacity::Unlimited, "T2", "0"),
        ];
        let gp_wishes: Vec<WishEntry> = ge_pe_courses
            .iter()
            .enumerate()
            .map(|(i, c)| WishEntry {
                rank: i + 1,
                course_id: c.course_id.clone(),
                name: c.course_name.clone(),
            })
            .collect();
        let gp_map = as_map(&ge_pe_courses);
        let gp_ctx = SimulationContext::new(&gp_wishes, &[], &gp_map, Some(&id), 200);
        let gp_eval = gp_ctx.evaluate_order(&[0, 1, 2, 3, 4, 5], None, &[]);
        let gp_rows = gp_ctx.format_wish_rows(&gp_eval);
        assert_eq!(gp_rows[2].flat_pct, "100");
        assert_eq!(gp_rows[3].flat_pct, "0"); // 4th GE blocked
        assert_eq!(gp_rows[4].flat_pct, "100");
        assert_eq!(gp_rows[5].flat_pct, "0"); // 2nd PE blocked
        assert_eq!(gp_ctx.compute_max_credits(), 6.0);
    }

    #[test]
    fn order_comparison_and_determinism() {
        let (wishes, pre, courses) = reference_fixture();
        let map = as_map(&courses);
        let id = four_year_sophomore();
        let ctx = SimulationContext::new(&wishes, &pre, &map, Some(&id), DEFAULT_TRIALS);

        // With needed group {FE1471701, FE2141701} and fav FE1471701:
        // keep FE1471701 first and promote FE2141701 (idx 4) to second.
        let cmp_need = compare_wish_orders(&ctx, 0, &[0, 4]);
        assert!(!cmp_need.kept_original);
        assert_eq!(cmp_need.best.order[0], 0);
        assert_eq!(cmp_need.best.order[1], 4);

        // Determinism: identical context produces identical rows and comparison.
        let ctx2 = SimulationContext::new(&wishes, &pre, &map, Some(&id), DEFAULT_TRIALS);
        let cmp_need2 = compare_wish_orders(&ctx2, 0, &[0, 4]);
        assert_eq!(cmp_need.best.order, cmp_need2.best.order);
        assert_eq!(
            cmp_need.best.scenarios[1].need_prob,
            cmp_need2.best.scenarios[1].need_prob
        );

        // Without a needed group, suggestion must not reduce worst-case average credits.
        let cmp_no_need = compare_wish_orders(&ctx, 0, &[]);
        let orig_worst_cr = cmp_no_need
            .original
            .scenarios
            .iter()
            .map(|s| s.avg_credits)
            .fold(f64::INFINITY, f64::min);
        let best_worst_cr = cmp_no_need
            .best
            .scenarios
            .iter()
            .map(|s| s.avg_credits)
            .fold(f64::INFINITY, f64::min);
        assert!(
            best_worst_cr + 0.1 >= orig_worst_cr,
            "best worst credits ({best_worst_cr}) < orig ({orig_worst_cr})"
        );
    }

    #[test]
    fn rounding_formatting_and_code_validation() {
        assert_eq!(format_scenario_pct(0, 20_000, true), "0");
        assert_eq!(format_scenario_pct(0, 20_000, false), "<5");
        assert_eq!(format_scenario_pct(100, 20_000, false), "<5");
        assert_eq!(format_scenario_pct(500, 20_000, false), "5");
        assert_eq!(format_scenario_pct(19_900, 20_000, false), ">95");
        assert_eq!(format_scenario_pct(20_000, 20_000, false), "100");
        assert_eq!(confidence_label(70.0, 95.0), "有把握");
        assert_eq!(confidence_label(69.9, 95.0), "不確定");
        assert_eq!(confidence_label(5.0, 30.0), "機會低");
        assert_eq!(confidence_label(5.0, 30.1), "不確定");

        let (wishes, _, courses) = reference_fixture();
        let map = as_map(&courses);
        assert_eq!(resolve_want_code("fe1471701", &wishes, &map), Ok(0));
        assert!(resolve_want_code("ZZ9999301", &wishes, &map).is_err());
        assert_eq!(
            resolve_need_codes("FE1471701, FE2141701, FE1471701", &wishes, &map),
            Ok(vec![0, 4])
        );
        assert!(resolve_need_codes("FE1471701, BADCODE", &wishes, &map).is_err());
    }

    #[test]
    fn exact_max_credits_beats_greedy_and_handles_20_wishes() {
        // Greedy taking 4-credit M1,T1 blocks two 3-credit courses (M1 and T1) = 6 credits.
        let courses = vec![
            make_course("EE1001301", "四學分", 10, Capacity::Unlimited, "M1,T1", "4"),
            make_course("EE1002301", "三學分甲", 10, Capacity::Unlimited, "M1", "3"),
            make_course("EE1003301", "三學分乙", 10, Capacity::Unlimited, "T1", "3"),
        ];
        let wishes: Vec<WishEntry> = courses
            .iter()
            .enumerate()
            .map(|(i, c)| WishEntry {
                rank: i + 1,
                course_id: c.course_id.clone(),
                name: c.course_name.clone(),
            })
            .collect();
        let map = as_map(&courses);
        let ctx = SimulationContext::new(&wishes, &[], &map, None, 100);
        assert_eq!(ctx.compute_max_credits(), 6.0);
    }

    #[test]
    #[ignore = "Performance benchmark for 20 wishes in release mode"]
    fn benchmark_20_wishes_comparison() {
        let id = four_year_sophomore();
        let mut courses = Vec::new();
        for i in 0..20 {
            let id_str = match i % 5 {
                0 => format!("FE10{:02}701", i),
                1 => format!("GE10{:02}301", i),
                2 => format!("TC20{:02}701", i),
                3 => format!("PE10{:02}301", i),
                _ => format!("EE30{:02}301", i),
            };
            let name = if i % 5 == 2 {
                format!("全民國防教育{}", i)
            } else {
                format!("課程{}", i)
            };
            let cap = Capacity::Limited(20 + (i as i32) * 3);
            let count = 40 + (i as i32) * 5;
            let day = ["M", "T", "W", "R", "F"][i % 5];
            let node = format!("{day}{},{day}{}", (i % 4) * 2 + 1, (i % 4) * 2 + 2);
            let cr = if i % 5 == 2 || i % 5 == 3 { "0" } else { "3" };
            courses.push(make_course(&id_str, &name, count, cap, &node, cr));
        }
        let wishes: Vec<WishEntry> = courses
            .iter()
            .enumerate()
            .map(|(i, c)| WishEntry {
                rank: i + 1,
                course_id: c.course_id.clone(),
                name: c.course_name.clone(),
            })
            .collect();
        let map = as_map(&courses);
        let start = std::time::Instant::now();
        let ctx = SimulationContext::new(&wishes, &[], &map, Some(&id), DEFAULT_TRIALS);
        let setup_ms = start.elapsed().as_secs_f64() * 1000.0;
        let cmp_start = std::time::Instant::now();
        let _res = compare_wish_orders(&ctx, 0, &[0, 5]);
        let cmp_ms = cmp_start.elapsed().as_secs_f64() * 1000.0;
        let max_cr_start = std::time::Instant::now();
        let _max_cr = ctx.compute_max_credits();
        let max_cr_ms = max_cr_start.elapsed().as_secs_f64() * 1000.0;
        println!(
            "20 wishes: setup={setup_ms:.1}ms, compare={cmp_ms:.1}ms, max_credits={max_cr_ms:.1}ms, total={:.1}ms",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
}
