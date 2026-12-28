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
const REGRET_TOL_PCT: f64 = 0.02;
/// Worst-case credit regrets closer than this are treated as equal: the scenarios are
/// assumptions, so a one-applicant change must not flip the suggestion.
const REGRET_TOL_CREDITS: f64 = 0.5;
const MEAN_TOL_CREDITS: f64 = 0.1;
const SACRIFICE_THRESHOLD_PCT: f64 = 0.10;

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
        self as usize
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
            (CourseKind::Defence, Scenario::Flat | Scenario::Typed) => (1, 6),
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
        Self {
            max_credits_tenths: is_four_year_1_to_3(identity)
                .then_some((MAX_CREDITS_YEAR_1_TO_3 * 10.0) as i32),
            max_ge: is_four_year_student(identity).then_some(MAX_GE_COURSES_FOUR_YEAR),
            max_pe: MAX_PE_COURSES,
        }
    }
}

fn credits_to_tenths(raw: &str) -> Option<i32> {
    parse_credit(raw).map(|c| (c * 10.0).round() as i32)
}

fn encode_periods(map: &mut HashMap<String, u8>, next_bit: &mut u8, node: &str) -> u128 {
    let mut mask = 0_u128;
    for period in parse_periods(node) {
        let bit = *map.entry(period).or_insert_with(|| {
            debug_assert!(*next_bit < 128, "at most 128 distinct periods expected");
            let b = *next_bit;
            *next_bit = next_bit.saturating_add(1);
            b
        });
        if bit < 128 {
            mask |= 1_u128 << bit;
        }
    }
    mask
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
    known: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WishScenarioResult {
    pub win_prob: f64,
    pub reach_prob: f64,
    pub skip_conflict_prob: f64,
    pub skip_credit_prob: f64,
    pub skip_ge_prob: f64,
    pub skip_pe_prob: f64,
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
    pub order: Vec<usize>,
    pub scenarios: [ScenarioEval; 3],
}

pub struct SimulationContext {
    wishes: Vec<SimCourse>,
    pre_assigned_mask: u128,
    pre_assigned_credits_tenths: i32,
    pre_assigned_ge: usize,
    pre_assigned_pe: usize,
    limits: StudentLimits,
    trials: usize,
    probs: Vec<f64>,
    uniforms: Vec<f64>,
    num_courses: usize,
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
    known: bool,
    p_false: f64,
    p_true: f64,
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
        let mut period_map = HashMap::new();
        let mut next_bit = 0_u8;
        let (mut pre_mask, mut pre_credits, mut pre_ge, mut pre_pe) = (0_u128, 0_i32, 0, 0);

        for pre in pre_assigned {
            let Some(course) = courses.get(&pre.course_id) else {
                continue;
            };
            pre_mask |= encode_periods(&mut period_map, &mut next_bit, &course.node);
            if let Some(c) = credits_to_tenths(&course.course_times) {
                pre_credits += c;
            }
            match classify_course_kind(&course.course_id, &course.course_name) {
                CourseKind::GeneralEducation => pre_ge += 1,
                CourseKind::Pe => pre_pe += 1,
                _ => {}
            }
        }

        let sim_wishes: Vec<SimCourse> = wishes
            .iter()
            .map(|wish| {
                if let Some(course) = courses.get(&wish.course_id) {
                    let parsed = credits_to_tenths(&course.course_times);
                    SimCourse {
                        course_id: wish.course_id.clone(),
                        course_name: course.course_name.clone(),
                        node: course.node.trim().to_string(),
                        credits_raw: course.course_times.trim().to_string(),
                        credits_tenths: parsed.unwrap_or(0),
                        credits_unparseable: parsed.is_none(),
                        student_count: course.student_count,
                        student_limit: course.student_limit.clone(),
                        capacity: course.capacity,
                        simple_success_rate: course.success_rate,
                        kind: classify_course_kind(&course.course_id, &course.course_name),
                        period_mask: encode_periods(&mut period_map, &mut next_bit, &course.node),
                        known: true,
                    }
                } else {
                    SimCourse {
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
                        known: false,
                    }
                }
            })
            .collect();

        let num_courses = sim_wishes.len();
        let mut probs = vec![0.0_f64; 3 * num_courses * num_courses * 2];
        for scenario in Scenario::ALL {
            let s = scenario.index();
            for (ci, c) in sim_wishes.iter().enumerate() {
                if !c.known {
                    continue;
                }
                for rank in 1..=num_courses {
                    for prev in [false, true] {
                        let idx = ((s * num_courses + ci) * num_courses + (rank - 1)) * 2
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
        let uniforms: Vec<f64> = (0..(trials * num_courses))
            .map(|_| rng.random::<f64>())
            .collect();

        Self {
            wishes: sim_wishes,
            pre_assigned_mask: pre_mask,
            pre_assigned_credits_tenths: pre_credits,
            pre_assigned_ge: pre_ge,
            pre_assigned_pe: pre_pe,
            limits,
            trials,
            probs,
            uniforms,
            num_courses,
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

    /// Single trial loop used for both fast candidate scoring and full per-wish diagnostics.
    fn simulate_order<const COLLECT_DETAILS: bool>(
        &self,
        order: &[usize],
        favourite: Option<usize>,
        need_flags: &[bool],
    ) -> [ScenarioEval; 3] {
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

        let mut fast = Vec::with_capacity(k);
        Scenario::ALL.map(|scenario| {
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
                    known: c.known,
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

            let (mut wins, mut reached) = if COLLECT_DETAILS {
                (vec![0_usize; k], vec![0_usize; k])
            } else {
                (Vec::new(), Vec::new())
            };
            let (mut skip_conflict, mut skip_credit, mut skip_ge, mut skip_pe) = if COLLECT_DETAILS
            {
                (
                    vec![0_usize; k],
                    vec![0_usize; k],
                    vec![0_usize; k],
                    vec![0_usize; k],
                )
            } else {
                (Vec::new(), Vec::new(), Vec::new(), Vec::new())
            };

            let (mut fav_wins, mut need_wins, mut total_credits_tenths) = (0_usize, 0_usize, 0_i64);

            for row in self.uniforms.chunks_exact(num_c) {
                let mut occ_mask = self.pre_assigned_mask;
                let mut credits = self.pre_assigned_credits_tenths;
                let mut ge_count = self.pre_assigned_ge;
                let mut pe_count = self.pre_assigned_pe;
                let (mut prev, mut won_fav, mut won_need) = (false, false, false);

                for (rank_idx, fw) in fast.iter().enumerate() {
                    let p = if prev { fw.p_true } else { fw.p_false };
                    if !COLLECT_DETAILS {
                        if p <= 0.0
                            || (fw.period_mask & occ_mask) != 0
                            || credits + fw.credits_tenths > max_credits
                            || (fw.is_ge && ge_count >= max_ge)
                            || (fw.is_pe && pe_count >= max_pe)
                        {
                            prev = false;
                            continue;
                        }
                    } else {
                        if !fw.known {
                            prev = false;
                            continue;
                        }
                        if (fw.period_mask & occ_mask) != 0 {
                            skip_conflict[rank_idx] += 1;
                            prev = false;
                            continue;
                        }
                        if credits + fw.credits_tenths > max_credits {
                            skip_credit[rank_idx] += 1;
                            prev = false;
                            continue;
                        }
                        if fw.is_ge && ge_count >= max_ge {
                            skip_ge[rank_idx] += 1;
                            prev = false;
                            continue;
                        }
                        if fw.is_pe && pe_count >= max_pe {
                            skip_pe[rank_idx] += 1;
                            prev = false;
                            continue;
                        }
                        reached[rank_idx] += 1;
                    }
                    if row[fw.ci] < p {
                        prev = true;
                        if COLLECT_DETAILS {
                            wins[rank_idx] += 1;
                        }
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

            let wish_results = if COLLECT_DETAILS {
                (0..k)
                    .map(|r| WishScenarioResult {
                        win_prob: (wins[r] as f64) * inv_t,
                        reach_prob: (reached[r] as f64) * inv_t,
                        skip_conflict_prob: (skip_conflict[r] as f64) * inv_t,
                        skip_credit_prob: (skip_credit[r] as f64) * inv_t,
                        skip_ge_prob: (skip_ge[r] as f64) * inv_t,
                        skip_pe_prob: (skip_pe[r] as f64) * inv_t,
                    })
                    .collect()
            } else {
                Vec::new()
            };

            ScenarioEval {
                wish_results,
                fav_prob: (fav_wins as f64) * inv_t,
                need_prob: (need_wins as f64) * inv_t,
                avg_credits: (total_credits_tenths as f64) * inv_t / 10.0,
            }
        })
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
        OrderEval {
            order: order.to_vec(),
            scenarios: self.simulate_order::<true>(order, favourite, &need_flags),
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
                    c.known
                        && c.credits_tenths > 0
                        && (c.period_mask & self.pre_assigned_mask) == 0
                        && self.limits.max_credits_tenths.is_none_or(|m| {
                            self.pre_assigned_credits_tenths + c.credits_tenths <= m
                        })
                        && (c.kind != CourseKind::GeneralEducation
                            || self.limits.max_ge.is_none_or(|m| self.pre_assigned_ge < m))
                        && (c.kind != CourseKind::Pe || self.pre_assigned_pe < self.limits.max_pe)
                })
                .collect();
        candidates.sort_by_key(|c| std::cmp::Reverse(c.credits_tenths));

        let mut suffix = vec![0_i32; candidates.len() + 1];
        for i in (0..candidates.len()).rev() {
            suffix[i] = suffix[i + 1] + candidates[i].credits_tenths;
        }

        struct Search<'a> {
            candidates: &'a [&'a SimCourse],
            suffix: &'a [i32],
            max_cap: Option<i32>,
            max_ge: Option<usize>,
            max_pe: usize,
            best: i32,
        }

        impl Search<'_> {
            fn dfs(&mut self, idx: usize, occ: u128, credits: i32, ge: usize, pe: usize) {
                if credits > self.best {
                    self.best = credits;
                }
                if idx == self.candidates.len() || self.max_cap.is_some_and(|m| self.best == m) {
                    return;
                }
                let ub = credits + self.suffix[idx];
                if self.max_cap.map_or(ub, |m| ub.min(m)) <= self.best {
                    return;
                }

                let (mut rem, mut ge_rem, mut pe_rem) = (0_i32, 0_i32, 0_i32);
                for c in &self.candidates[idx..] {
                    if (c.period_mask & occ) != 0
                        || self.max_cap.is_some_and(|m| credits + c.credits_tenths > m)
                        || (c.kind == CourseKind::GeneralEducation
                            && self.max_ge.is_some_and(|m| ge >= m))
                        || (c.kind == CourseKind::Pe && pe >= self.max_pe)
                    {
                        continue;
                    }
                    if c.kind == CourseKind::GeneralEducation && self.max_ge.is_some() {
                        ge_rem = ge_rem.max(c.credits_tenths);
                    } else if c.kind == CourseKind::Pe {
                        pe_rem = pe_rem.max(c.credits_tenths);
                    } else {
                        rem += c.credits_tenths;
                    }
                }
                let mut tight_ub = credits + rem;
                if let Some(m) = self.max_ge {
                    tight_ub += (m.saturating_sub(ge) as i32) * ge_rem;
                }
                if self.max_pe > pe {
                    tight_ub += ((self.max_pe - pe) as i32) * pe_rem;
                }
                if self.max_cap.map_or(tight_ub, |m| tight_ub.min(m)) <= self.best {
                    return;
                }

                let c = self.candidates[idx];
                let can_take = (c.period_mask & occ) == 0
                    && self.max_cap.is_none_or(|m| credits + c.credits_tenths <= m)
                    && (c.kind != CourseKind::GeneralEducation
                        || self.max_ge.is_none_or(|m| ge < m))
                    && (c.kind != CourseKind::Pe || pe < self.max_pe);
                if can_take {
                    self.dfs(
                        idx + 1,
                        occ | c.period_mask,
                        credits + c.credits_tenths,
                        ge + usize::from(c.kind == CourseKind::GeneralEducation),
                        pe + usize::from(c.kind == CourseKind::Pe),
                    );
                }
                self.dfs(idx + 1, occ, credits, ge, pe);
            }
        }

        let mut search = Search {
            candidates: &candidates,
            suffix: &suffix,
            max_cap: self.limits.max_credits_tenths,
            max_ge: self.limits.max_ge,
            max_pe: self.limits.max_pe,
            best: self.pre_assigned_credits_tenths,
        };
        search.dfs(
            0,
            self.pre_assigned_mask,
            self.pre_assigned_credits_tenths,
            self.pre_assigned_ge,
            self.pre_assigned_pe,
        );
        search.best as f64 / 10.0
    }

    fn format_wish_prob(&self, course: &SimCourse, r: WishScenarioResult) -> String {
        let certain_100 = course.capacity.is_certain(course.student_count) && r.reach_prob >= 1.0;
        let certain_0 = course.capacity == Capacity::LimitedZero || r.reach_prob <= 0.0;
        format_rounded_pct(r.win_prob, certain_100, certain_0)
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
                        enrollment: "-".to_string(),
                        simple_rate: "-".to_string(),
                        flat_pct: "-".to_string(),
                        typed_pct: "-".to_string(),
                        rush_pct: "-".to_string(),
                        confidence: "-".to_string(),
                    };
                }

                let r = [0, 1, 2].map(|s| eval.scenarios[s].wish_results[rank_idx]);
                let min_pct = r[0].win_prob.min(r[1].win_prob).min(r[2].win_prob) * 100.0;
                let max_pct = r[0].win_prob.max(r[1].win_prob).max(r[2].win_prob) * 100.0;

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
                    enrollment: format!("{}/{}", c.student_count, c.student_limit),
                    simple_rate: format!("{}", c.simple_success_rate),
                    flat_pct: self.format_wish_prob(c, r[0]),
                    typed_pct: self.format_wish_prob(c, r[1]),
                    rush_pct: self.format_wish_prob(c, r[2]),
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
                reasons.push("已選上體育");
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
    #[tabled(rename = "節次")]
    pub node: String,
    #[tabled(rename = "學分")]
    pub credits: String,
    #[tabled(rename = "人數/上限")]
    pub enrollment: String,
    #[tabled(rename = "比例%")]
    pub simple_rate: String,
    #[tabled(rename = "分散%")]
    pub flat_pct: String,
    #[tabled(rename = "依類型%")]
    pub typed_pct: String,
    #[tabled(rename = "搶課%")]
    pub rush_pct: String,
    #[tabled(rename = "把握")]
    pub confidence: String,
}

/// Shared probability formatter: rounds to the nearest 5 with `<5` and `>95` at the ends.
pub fn format_rounded_pct(prob: f64, certain_100: bool, certain_0: bool) -> String {
    if certain_100 {
        return "100".to_string();
    }
    if certain_0 {
        return "0".to_string();
    }
    let pct = (prob * 100.0).clamp(0.0, 100.0);
    let rounded = ((pct / 5.0).round() * 5.0) as i32;
    if rounded <= 0 {
        "<5".to_string()
    } else if rounded >= 100 {
        ">95".to_string()
    } else {
        rounded.to_string()
    }
}

pub fn format_skip_range(min_prob: f64, max_prob: f64) -> String {
    let low = format_rounded_pct(min_prob, min_prob >= 1.0, min_prob <= 0.0);
    let high = format_rounded_pct(max_prob, max_prob >= 1.0, max_prob <= 0.0);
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
    pub label: String,
    pub drops: Vec<(&'static str, String, String)>,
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

fn select_best_candidate(
    evals: &[CandidateMetrics],
    original_order: &[usize],
    has_needed: bool,
) -> usize {
    let mut survivors: Vec<usize> = (0..evals.len()).collect();
    survivors = filter_by_minimax_regret(&survivors, evals, REGRET_TOL_PCT, |m| m.0);
    if has_needed {
        survivors = filter_by_minimax_regret(&survivors, evals, REGRET_TOL_PCT, |m| m.1);
    }
    survivors = filter_by_minimax_regret(&survivors, evals, REGRET_TOL_CREDITS, |m| m.2);

    // Orders with a similar worst case can still differ a lot in the other scenarios:
    // keep only those close to the best mean credits so a dominated order never wins.
    let mean_credits = |i: usize| evals[i].scenarios.iter().map(|m| m.2).sum::<f64>() / 3.0;
    let best_mean = survivors
        .iter()
        .map(|&i| mean_credits(i))
        .fold(f64::NEG_INFINITY, f64::max);
    survivors.retain(|&i| mean_credits(i) >= best_mean - MEAN_TOL_CREDITS - 1e-12);

    if let Some(&orig_idx) = survivors
        .iter()
        .find(|&&i| evals[i].order == original_order)
    {
        return orig_idx;
    }
    survivors
        .into_iter()
        .min_by_key(|&i| {
            let moved = evals[i]
                .order
                .iter()
                .zip(original_order.iter())
                .filter(|(a, b)| a != b)
                .count();
            (moved, i)
        })
        .unwrap_or(0)
}

fn wish_result_by_course(eval: &OrderEval, course_idx: usize, s: usize) -> WishScenarioResult {
    eval.order
        .iter()
        .position(|&ci| ci == course_idx)
        .map(|rank_idx| eval.scenarios[s].wish_results[rank_idx])
        .unwrap_or_default()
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
        let sc = ctx.simulate_order::<false>(&order, Some(favourite), &need_flags);
        let scenarios = [0, 1, 2].map(|s| (sc[s].fav_prob, sc[s].need_prob, sc[s].avg_credits));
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

    for _ in 0..MAX_IMPROVEMENT_ROUNDS {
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
        // Needed-group drops appear first when the favourite takes priority.
        if has_needed {
            let mut drops = Vec::new();
            for scenario in Scenario::ALL {
                let s = scenario.index();
                let from = original.scenarios[s].need_prob;
                let to = best.scenarios[s].need_prob;
                if from - to >= SACRIFICE_THRESHOLD_PCT - 1e-12 {
                    let from_txt = format_rounded_pct(from, from >= 1.0, from <= 0.0);
                    let to_txt = format_rounded_pct(to, to >= 1.0, to <= 0.0);
                    if from_txt != to_txt {
                        drops.push((scenario.label(), from_txt, to_txt));
                    }
                }
            }
            if !drops.is_empty() {
                sacrifices.push(SacrificeItem {
                    label: "至少一門（指定群組）".to_string(),
                    drops,
                });
            }
        }

        for ci in 0..ctx.num_wishes() {
            let c = &ctx.wishes[ci];
            if !c.known {
                continue;
            }
            let mut drops = Vec::new();
            for scenario in Scenario::ALL {
                let s = scenario.index();
                let r_from = wish_result_by_course(&original, ci, s);
                let r_to = wish_result_by_course(&best, ci, s);
                if r_from.win_prob - r_to.win_prob >= SACRIFICE_THRESHOLD_PCT - 1e-12 {
                    let from_txt = ctx.format_wish_prob(c, r_from);
                    let to_txt = ctx.format_wish_prob(c, r_to);
                    if from_txt != to_txt {
                        drops.push((scenario.label(), from_txt, to_txt));
                    }
                }
            }
            if !drops.is_empty() {
                sacrifices.push(SacrificeItem {
                    label: format!("{} {}", c.course_id, c.course_name),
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

fn resolve_single_code(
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

pub fn resolve_want_code(
    input: &str,
    wishes: &[WishEntry],
    courses: &HashMap<String, &Course>,
) -> Result<usize, String> {
    resolve_single_code(input, wishes, courses)
}

pub fn resolve_need_codes(
    input: &str,
    wishes: &[WishEntry],
    courses: &HashMap<String, &Course>,
) -> Result<Vec<usize>, String> {
    let mut indices = Vec::new();
    let mut seen = HashSet::new();
    for raw in input.split(',') {
        if raw.trim().is_empty() {
            continue;
        }
        let pos = resolve_single_code(raw, wishes, courses)?;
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
    fn reference_values_and_new_display_rules() {
        let (wishes, pre, courses) = reference_fixture();
        let map = as_map(&courses);
        let id = four_year_sophomore();
        let ctx = SimulationContext::new(&wishes, &pre, &map, Some(&id), DEFAULT_TRIALS);

        let eval_listed = ctx.evaluate_order(&(0..8).collect::<Vec<_>>(), Some(0), &[0, 4]);
        let expected_listed = [
            (78.0, 78.0, 100.0, 29.0, 100.0, 13.4),
            (39.0, 39.0, 89.0, 100.0, 100.0, 14.4),
            (26.0, 26.0, 37.0, 55.0, 100.0, 11.3),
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

        // New display rule: oversubscribed EE3005301 (59/50) shows >95, not 100;
        // reached-but-rare TC2004701 (216/60) at rank 6 shows <5, not 0.
        let rows = ctx.format_wish_rows(&eval_listed);
        assert_eq!(rows[3].flat_pct, ">95");
        assert_eq!(rows[3].typed_pct, ">95");
        assert_eq!(rows[3].rush_pct, ">95");
        assert_eq!(rows[5].flat_pct, "<5");
        assert_eq!(rows[7].flat_pct, "100");
        assert_eq!(rows[0].enrollment, "305/40");
        assert_eq!(rows[7].enrollment, "58/不限");

        let eval_moved = ctx.evaluate_order(&[0, 4, 1, 2, 3, 5, 6, 7], Some(0), &[0, 4]);
        let expected_moved = [
            (78.0, 100.0, 100.0, 0.0, 99.0, 13.0),
            (39.0, 81.0, 2.0, 100.0, 100.0, 12.7),
            (26.0, 29.0, 0.0, 5.0, 99.0, 8.7),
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
        assert!(p_prev < p_no_prev);
    }

    #[test]
    fn conflicts_limits_and_max_credits() {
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
        assert_eq!(rows[1].flat_pct, "0");
        assert_eq!(rows[2].flat_pct, "0");
        assert_eq!(rows[3].flat_pct, "0");
        assert_eq!(ctx.compute_max_credits(), 25.0);

        // GE quota (3 for 四技) and PE once (skip label: 已選上體育).
        let gp_courses = vec![
            make_course("GE1001301", "通識一", 10, Capacity::Unlimited, "M1", "2"),
            make_course("GE1002301", "通識二", 10, Capacity::Unlimited, "M2", "2"),
            make_course("GE1003301", "通識三", 10, Capacity::Unlimited, "M3", "2"),
            make_course("GE1004301", "通識四", 10, Capacity::Unlimited, "M4", "2"),
            make_course("PE1001301", "體育一", 10, Capacity::Unlimited, "T1", "0"),
            make_course("PE1002301", "體育二", 10, Capacity::Unlimited, "T2", "0"),
        ];
        let gp_wishes: Vec<WishEntry> = gp_courses
            .iter()
            .enumerate()
            .map(|(i, c)| WishEntry {
                rank: i + 1,
                course_id: c.course_id.clone(),
                name: c.course_name.clone(),
            })
            .collect();
        let gp_map = as_map(&gp_courses);
        let gp_ctx = SimulationContext::new(&gp_wishes, &[], &gp_map, Some(&id), 200);
        let gp_eval = gp_ctx.evaluate_order(&[0, 1, 2, 3, 4, 5], None, &[]);
        let gp_rows = gp_ctx.format_wish_rows(&gp_eval);
        assert_eq!(gp_rows[3].flat_pct, "0");
        assert_eq!(gp_rows[5].flat_pct, "0");
        assert_eq!(gp_ctx.compute_max_credits(), 6.0);
        let warnings = gp_ctx.skip_warnings(&gp_eval);
        assert!(warnings.iter().any(|w| w.reasons.contains(&"已選上體育")));

        // Exact max credits beats greedy (4cr M1,T1 vs two 3cr M1 and T1 = 6cr).
        let exact_courses = vec![
            make_course("EE1001301", "四學分", 10, Capacity::Unlimited, "M1,T1", "4"),
            make_course("EE1002301", "三學分甲", 10, Capacity::Unlimited, "M1", "3"),
            make_course("EE1003301", "三學分乙", 10, Capacity::Unlimited, "T1", "3"),
        ];
        let exact_wishes: Vec<WishEntry> = exact_courses
            .iter()
            .enumerate()
            .map(|(i, c)| WishEntry {
                rank: i + 1,
                course_id: c.course_id.clone(),
                name: c.course_name.clone(),
            })
            .collect();
        let exact_map = as_map(&exact_courses);
        assert_eq!(
            SimulationContext::new(&exact_wishes, &[], &exact_map, None, 100).compute_max_credits(),
            6.0
        );
    }

    #[test]
    fn order_comparison_determinism_and_needed_sacrifice_first() {
        let (wishes, pre, courses) = reference_fixture();
        let map = as_map(&courses);
        let id = four_year_sophomore();
        let ctx = SimulationContext::new(&wishes, &pre, &map, Some(&id), DEFAULT_TRIALS);

        let cmp_need = compare_wish_orders(&ctx, 0, &[0, 4]);
        assert!(!cmp_need.kept_original);
        assert_eq!(cmp_need.best.order[0], 0);
        assert_eq!(cmp_need.best.order[1], 4);

        let ctx2 = SimulationContext::new(&wishes, &pre, &map, Some(&id), DEFAULT_TRIALS);
        let cmp_need2 = compare_wish_orders(&ctx2, 0, &[0, 4]);
        assert_eq!(cmp_need.best.order, cmp_need2.best.order);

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
        assert!(best_worst_cr + 0.1 >= orig_worst_cr);

        // Starting with the backup English course 2nd, the suggestion must not settle for an
        // order that the fixture order matches or beats in every scenario.
        let backup_second = [0, 4, 1, 2, 3, 5, 6, 7].map(|i: usize| wishes[i].clone());
        let ctx3 = SimulationContext::new(&backup_second, &pre, &map, Some(&id), DEFAULT_TRIALS);
        let cmp_backup = compare_wish_orders(&ctx3, 0, &[]);
        let mean = |e: &OrderEval| e.scenarios.iter().map(|s| s.avg_credits).sum::<f64>() / 3.0;
        assert!(mean(&cmp_backup.best) + 0.15 >= mean(&cmp_no_need.original));

        // When favourite conflicts with the needed group and starts behind it, promoting the
        // favourite drops needed-group probability and that drop appears as the first sacrifice.
        let conflict_courses = vec![
            make_course("EE1001301", "必選課", 10, Capacity::Unlimited, "M1", "3"),
            make_course("EE1002301", "最想上", 10, Capacity::Unlimited, "M1", "3"),
        ];
        let conflict_wishes: Vec<WishEntry> = conflict_courses
            .iter()
            .enumerate()
            .map(|(i, c)| WishEntry {
                rank: i + 1,
                course_id: c.course_id.clone(),
                name: c.course_name.clone(),
            })
            .collect();
        let conflict_map = as_map(&conflict_courses);
        let conflict_ctx = SimulationContext::new(&conflict_wishes, &[], &conflict_map, None, 200);
        let cmp_sac = compare_wish_orders(&conflict_ctx, 1, &[0]);
        assert!(!cmp_sac.kept_original);
        assert_eq!(cmp_sac.sacrifices[0].label, "至少一門（指定群組）");
    }

    #[test]
    fn formatting_and_code_validation() {
        assert_eq!(format_rounded_pct(0.0, false, true), "0");
        assert_eq!(format_rounded_pct(0.0, false, false), "<5");
        assert_eq!(format_rounded_pct(0.01, false, false), "<5");
        assert_eq!(format_rounded_pct(0.025, false, false), "5");
        assert_eq!(format_rounded_pct(0.999, false, false), ">95");
        assert_eq!(format_rounded_pct(1.0, false, false), ">95");
        assert_eq!(format_rounded_pct(1.0, true, false), "100");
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
