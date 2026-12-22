//! Pure decision logic and the GRUB snippet installer.

const SNIPPET_TEMPLATE: &str = include_str!("grub-custom.cfg");

/// First line of our block in `custom.cfg`; `name` is ours or the former name.
pub fn mark_begin(name: &str) -> String {
    format!("# BEGIN {name} v1")
}

pub fn mark_end(name: &str) -> String {
    format!("# END {name}")
}

pub fn snippet(name: &str) -> String {
    SNIPPET_TEMPLATE.replace("@NAME@", name)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Assessment {
    /// Not in a trial.
    Idle,
    /// Counter without a target: clear it.
    Stale,
    /// Running the trial deployment with attempts left.
    TrialInProgress,
    /// Running the trial deployment but its attempts are used up or unknown.
    Exhausted { target: String },
    /// Booted something else: the trial failed and we were sent back.
    FellBack { target: String },
}

pub fn assess(counter: Option<i32>, target: Option<&str>, booted: &str) -> Assessment {
    let Some(t) = target else {
        return if counter.is_some() { Assessment::Stale } else { Assessment::Idle };
    };
    let target = t.to_string();
    if t != booted {
        Assessment::FellBack { target }
    } else if counter.is_none_or(|c| c < 0) {
        // GRUB only counts a present counter, so a missing one can never
        // fall back on its own: fail closed.
        Assessment::Exhausted { target }
    } else {
        Assessment::TrialInProgress
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum OnFailure {
    RollbackNow,
    Reboot,
}

/// After a failed health check: reboot for another counted attempt, or roll
/// back now if this was the last one.
pub fn on_check_failure(counter: Option<i32>) -> OnFailure {
    if counter.is_some_and(|c| c > 0) {
        OnFailure::Reboot
    } else {
        OnFailure::RollbackNow
    }
}

/// Replace (or append) our marked block, preserving other content.
pub fn merge_custom_cfg(existing: &str, name: &str) -> String {
    let (begin, end_mark) = (mark_begin(name), mark_end(name));
    let block = format!("{begin}\n{}{end_mark}\n", snippet(name));
    if let (Some(b), Some(e)) = (existing.find(&begin), existing.find(&end_mark)) {
        if b < e {
            let mut end = e + end_mark.len();
            if existing[end..].starts_with('\n') {
                end += 1;
            }
            return format!("{}{block}{}", &existing[..b], &existing[end..]);
        }
    }
    let sep = if existing.is_empty() || existing.ends_with('\n') { "" } else { "\n" };
    format!("{existing}{sep}{block}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assessments() {
        let fell = |t: &str| Assessment::FellBack { target: t.into() };
        let spent = |t: &str| Assessment::Exhausted { target: t.into() };
        assert_eq!(assess(None, None, "A"), Assessment::Idle);
        assert_eq!(assess(Some(2), None, "A"), Assessment::Stale);
        assert_eq!(assess(Some(2), Some("B"), "B"), Assessment::TrialInProgress);
        assert_eq!(assess(Some(0), Some("B"), "B"), Assessment::TrialInProgress);
        assert_eq!(assess(Some(-1), Some("B"), "B"), spent("B"));
        assert_eq!(assess(None, Some("B"), "B"), spent("B"));
        assert_eq!(assess(Some(-1), Some("B"), "A"), fell("B"));
        assert_eq!(assess(Some(2), Some("B"), "A"), fell("B"));
        assert_eq!(assess(None, Some("B"), "A"), fell("B"));
    }

    #[test]
    fn failure_policy() {
        assert_eq!(on_check_failure(Some(2)), OnFailure::Reboot);
        assert_eq!(on_check_failure(Some(1)), OnFailure::Reboot);
        for c in [Some(0), Some(-1), None] {
            assert_eq!(on_check_failure(c), OnFailure::RollbackNow);
        }
    }

    #[test]
    fn custom_cfg_merge_is_idempotent_and_preserves_foreign_content() {
        let begin = mark_begin("bootguard");
        let once = merge_custom_cfg("set foo=bar\n", "bootguard");
        assert!(once.starts_with("set foo=bar\n") && once.contains("decrement bg_counter"));
        assert!(once.contains("# bootguard: count boot attempts"));
        assert_eq!(merge_custom_cfg(&once, "bootguard"), once);
        let again = merge_custom_cfg(&format!("{once}menuentry x {{ }}\n"), "bootguard");
        assert!(again.ends_with("menuentry x { }\n"));
        assert_eq!(again.matches(&begin).count(), 1);
        assert_eq!(merge_custom_cfg("", "bootguard").matches(&begin).count(), 1);
    }

    /// What the former binary wrote into `custom.cfg`: after a rollback to it, it must
    /// still recognise the block, or it would add one and count every boot twice.
    const LEGACY_BLOCK: &str = include_str!("../testdata/legacy-custom.cfg");
    const LEGACY: &str = "agenticlinux-bootguard";

    /// The former binary's `snippet_present`: its marker and its whole snippet.
    fn former_binary_finds_its_block(custom_cfg: &str) -> bool {
        let snippet = LEGACY_BLOCK.split_once('\n').unwrap().1.strip_suffix("# END agenticlinux-bootguard\n").unwrap();
        custom_cfg.contains("# BEGIN agenticlinux-bootguard v1") && custom_cfg.contains(snippet)
    }

    #[test]
    fn block_for_the_former_name_is_byte_identical_to_the_former_binarys() {
        assert_eq!(mark_begin(LEGACY), "# BEGIN agenticlinux-bootguard v1");
        assert_eq!(mark_end(LEGACY), "# END agenticlinux-bootguard");
        assert_eq!(merge_custom_cfg("", LEGACY), LEGACY_BLOCK);
        let foreign = "set foo=bar\n";
        assert_eq!(merge_custom_cfg(foreign, LEGACY), format!("{foreign}{LEGACY_BLOCK}"));
        assert!(former_binary_finds_its_block(&merge_custom_cfg(foreign, LEGACY)));
        assert!(!former_binary_finds_its_block(&merge_custom_cfg(foreign, "bootguard")), "the check does detect a different block");
    }

    #[test]
    fn merge_does_not_duplicate_a_block_the_former_binary_wrote() {
        for existing in [LEGACY_BLOCK.to_string(), format!("set a=b\n{LEGACY_BLOCK}menuentry x {{ }}\n")] {
            let merged = merge_custom_cfg(&existing, LEGACY);
            assert_eq!(merged, existing);
            assert_eq!(merged.matches("# BEGIN").count(), 1);
        }
    }
}
