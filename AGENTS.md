# Course Order Assistant

Rust CLI for NTUST course-choice analysis and vacancy monitoring with ntfy notifications.
Preserve both analysis and monitoring.

## Documentation

- README.md retains the upstream project introduction, analysis tutorial, official downloads, issue tracker and Star History. Keep monitoring details in docs/monitoring.md and link to it from the README.
- The monitoring guide is the single source for setup, delivery rules, privacy, test-version migration and verification commands. Do not reintroduce duplicate backup READMEs or obsolete feature/release notes.
- README download links point to this fork's latest release (`https://github.com/jamie950315/Course-order-assistant_Pro-Max/releases/latest`) using actual published asset filenames. Keep a visible credit and link to upstream (`NTUST-Tool/Course-order-assistant`), keep Issues links pointing upstream (issues are disabled on this fork), and note that features newer than the latest published release require building from source. Do not invent release versions or claim mobile delivery based only on server-side tests.
- Preserve upstream tutorial images. Unreferenced fork screenshots have not been removed or adopted as current monitoring instructions.

## Dependencies and verification

- Keep upstream dependency updates and the monitor-specific rand and chrono dependencies.
- reqwest 0.13 requires explicit `query`; preserve upstream `native-tls-vendored` for the Linux musl build.
- Commit Cargo.lock and verify with `cargo test --locked`, `cargo build --release --locked`, and a menu/exit smoke test.
- Dependency regression tests are in src/dependency_tests.rs. Default runs use only loopback notification servers. The ignored live_ntfy_subscription_roundtrip test publishes one synthetic message to a random public topic and requires explicit approval.
- Real monitoring needs school API access and an explicitly approved notification destination; offline tests do not prove delivery.

## Runtime contracts

- One stdin reader serves menus and monitoring. EOF exits cleanly; Q cancels polling, retries, notifications and countdown waits.
- HTTP clients have a 10-second connect timeout and 20-second request timeout.
- Count vacancy notifications only after successful delivery; failed attempts remain eligible on the next polling cycle.
- Store a random 256-bit ntfy topic as exactly 64 hexadecimal characters (ntfy's length limit) in course_assistant_config.json beside the executable. Legacy configs migrate on first monitoring start and require re-subscription; student IDs and hardware fingerprints are no longer used. Repair the unreleased 71-character format by removing its course- prefix.
- Topic names are not encryption or authentication. Treat the config and topic as private; never print them in test logs or commit them.
- Missing configs use defaults; unreadable, invalid or unwritable configs produce errors instead of silent resets.
- Configuration writes use tempfile and replace the destination only after the complete new file is written; Unix files are owner-only.
- Selection phase chooses `Restrict1` (preregistration, `--phase pre`) or `Restrict2` (add/drop and freshman first-semester preregistration, `--phase adddrop`). Analysis defaults to preregistration for pages with `#cartTable` (stating so) and prompts with Enter = preregistration otherwise; monitoring prompts with Enter = add/drop. Passing `--phase` skips the prompt in both modes. PE per-department limits remain active.
- Capacity `9999` means unlimited and displays as `不限`; it is always winnable in analysis and always vacant in monitoring.
- When `#cartTable` provides wish order (and `#DetermineTable` provides pre-assigned courses), analysis prints rows in wish order (not split safe/unsafe), lists time conflicts among wishes and pre-assigned courses, and reports credits (warning below 16 or above 25 only for 四技一/二/三年級, noting school rules prevail). In preregistration with wish order, `src/simulation.rs` runs a deterministic fixed-seed paired Monte Carlo simulation (20,000 trials, bitmask periods, reused uniforms per course/trial) using `binomial_win_probability` across three assumed scenarios (分散/依類型/搶課, `RIVAL_PREV_WIN_SHARE = 0.5`), enforcing conflicts, credit cap 25 (四技一至三年級), GE quota 3 (四技), and PE once; failed lookups keep their rank position, are excluded from simulation, and reset the preceding-win flag. Wish-order comparison accepts `--want`/`--need` or prompts via the single stdin reader (EOF exits cleanly) and searches single-wish moves (up to 5 rounds) by lexicographic minimax regret. Non-wish pages and add/drop keep their existing layouts.
- Monitoring terminal output and ntfy vacancy messages include a short eligibility reminder (class/department restrictions) and non-empty `Contents` remarks; titles and delivery-count rules remain unchanged. Null or missing `Node`/`Contents` fields must not crash, and failed course lookups must be reported without hiding other results.

## Verified environments

- macOS: tests, clippy, release build, and a real ntfy subscribe/publish/receive roundtrip pass. This does not establish mobile push delivery.
- Windows x86_64 MSVC (Rust 1.95) and Linux x86_64 GNU (Rust 1.96): tests, release builds, menu/EOF/help smoke tests, and live school API checks pass.
- Linux x86_64 musl (Rust 1.96): release build, tests, menu/EOF/help smoke tests, and live school API checks pass using the upstream publication target.
- Remote verification uses isolated scratch directories and does not deploy services or publish release assets.

## CI and releases

CI runs tests, release builds and executable smoke tests on macOS, Windows and Linux musl. Pushes to `rust`, pull requests and manual workflow runs only upload build artifacts; they never create releases or alter existing release assets. Workflow permissions are read-only.

Publishing is a separate explicit action: select a successful CI run for the exact commit, download and verify its artifacts, choose an unused version tag, and create a new release with those files. Prefer a draft for verification before publication. Never overwrite an existing version's assets or move its tag. See docs/releasing.md.

Never commit student configuration, credentials, runtime files or build outputs.
