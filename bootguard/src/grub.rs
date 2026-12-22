//! GRUB boot counting on ostree: bg_counter/bg_target/fallback in grubenv and
//! a snippet in custom.cfg that decrements the counter on every boot attempt.

use crate::paths::{self, abs};
use crate::sys::{self, BootRw};
use crate::{grubenv, info, state};

fn grubenv_path() -> String {
    abs("/boot/grub2/grubenv")
}
fn grub_cfg() -> String {
    abs("/boot/grub2/grub.cfg")
}
fn custom_cfg() -> String {
    abs("/boot/grub2/custom.cfg")
}
pub const V_COUNTER: &str = "bg_counter";
pub const V_TARGET: &str = "bg_target";
pub const V_FALLBACK: &str = "fallback";

pub fn read_env() -> Result<grubenv::Env, String> {
    grubenv::read_file(&grubenv_path()).map(|(e, _)| e)
}

/// Edit grubenv in place, then checkpoint /boot so GRUB sees the change.
fn update_env(f: impl FnOnce(&mut grubenv::Env) -> Result<(), String>) -> Result<(), String> {
    {
        let _rw = BootRw::acquire()?;
        let (mut env, size) = grubenv::read_file(&grubenv_path())?;
        f(&mut env)?;
        grubenv::write_in_place(&grubenv_path(), &env, size)?;
    }
    sys::freeze_thaw("/boot").map_err(|e| format!("could not checkpoint /boot: {e}"))
}

pub fn clear_trial() -> Result<(), String> {
    update_env(|e| {
        [V_COUNTER, V_TARGET, V_FALLBACK].iter().for_each(|k| e.unset(k));
        Ok(())
    })
}

/// Without this, an automount over /boot shows up only as a missing file.
fn check_boot_dir() -> Result<(), String> {
    let cfg = grub_cfg();
    std::fs::metadata(&cfg).map(|_| ()).map_err(|e| {
        format!("/boot is not the boot directory (cannot read {cfg}: {e}). If systemd automounts it, run `systemctl mask boot.automount` and reboot")
    })
}

pub fn arm(digest: &str, attempts: u32) -> Result<(), String> {
    check_boot_dir()?;
    setup()?;
    let attempts = attempts.to_string();
    update_env(|e| {
        e.set(V_COUNTER, &attempts)?;
        e.set(V_TARGET, digest)?;
        e.set(V_FALLBACK, "1")
    })
}

/// Does grub.cfg actually `source` a file named custom.cfg (not just mention or
/// comment it)?
pub fn sources_custom_cfg(text: &str) -> bool {
    text.lines().any(|l| {
        let mut w = l.split_whitespace();
        let loads = matches!(w.next(), Some("source" | "configfile" | "."));
        let file = w.next().map(|a| a.trim_matches(['"', '\'']));
        loads && file.is_some_and(|f| f == "custom.cfg" || f.ends_with("/custom.cfg"))
    })
}

pub fn snippet_present() -> bool {
    let name = paths::grub_block_name();
    std::fs::read_to_string(custom_cfg()).is_ok_and(|t| t.contains(&state::mark_begin(&name)) && t.contains(&state::snippet(&name)))
}

pub fn setup() -> Result<(), String> {
    // Unless grub.cfg sources custom.cfg the counter never decrements, so a
    // failing trial would reboot forever: refuse rather than arm.
    let (grub_cfg, custom_cfg) = (grub_cfg(), custom_cfg());
    let text = std::fs::read_to_string(&grub_cfg).map_err(|e| format!("cannot read {grub_cfg}: {e}"))?;
    if !sources_custom_cfg(&text) {
        return Err(format!("{grub_cfg} does not source custom.cfg, so boot counting cannot work"));
    }
    if snippet_present() {
        return Ok(());
    }
    let merged = state::merge_custom_cfg(&sys::read_or_empty(&custom_cfg)?, &paths::grub_block_name());
    {
        let _rw = BootRw::acquire()?;
        std::fs::write(&custom_cfg, merged).map_err(|e| format!("write {custom_cfg}: {e}"))?;
    }
    sys::freeze_thaw("/boot")?;
    info!("installed GRUB boot-counting snippet in {custom_cfg}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{assess, Assessment};

    #[test]
    fn only_an_active_source_line_counts() {
        let real = "if [ -f $prefix/custom.cfg ]; then\n  source $prefix/custom.cfg\nfi\n";
        assert!(sources_custom_cfg(real));
        assert!(sources_custom_cfg("configfile ${prefix}/custom.cfg\n"));
        assert!(!sources_custom_cfg("# source $prefix/custom.cfg\n"));
        assert!(!sources_custom_cfg("if [ -f $prefix/custom.cfg ]; then\nfi\n"));
        assert!(!sources_custom_cfg("echo custom.cfg\n"));
        assert!(!sources_custom_cfg("source $prefix/custom.cfg.bak\n"));
        assert!(!sources_custom_cfg("source $prefix/my-custom.cfg\n"));
        assert!(sources_custom_cfg("  source \"${prefix}/custom.cfg\"\n"));
        assert!(!sources_custom_cfg(""));
    }

    const LEGACY_BLOCK: &str = include_str!("../testdata/legacy-custom.cfg");
    const SOURCES: &str = "if [ -f $prefix/custom.cfg ]; then\n  source $prefix/custom.cfg\nfi\n";

    /// A machine the former binary armed: three attempts for image B, written
    /// into grubenv, with its own block in custom.cfg.
    fn armed_by_former_binary(root: &paths::TestRoot) {
        let mut env = grubenv::Env::default();
        env.set("boot_success", "1").unwrap();
        env.set(V_COUNTER, "3").unwrap();
        env.set(V_TARGET, "sha256:bbbb").unwrap();
        env.set(V_FALLBACK, "1").unwrap();
        root.put("/boot/grub2/grubenv", String::from_utf8(env.serialize(1024).unwrap()).unwrap());
        root.put("/boot/grub2/grub.cfg", SOURCES);
        root.put("/boot/grub2/custom.cfg", format!("set foo=bar\n{LEGACY_BLOCK}"));
    }

    #[test]
    fn state_armed_by_the_former_binary_is_assessed_as_a_trial() {
        let root = paths::TestRoot::new("grub-armed");
        paths::set_legacy(Some("agenticlinux-bootguard".into()));
        armed_by_former_binary(&root);
        let booted = crate::bootc::Deployment { digest: "sha256:bbbb".into(), ..Default::default() };
        let (counter, target) = crate::backend::Backend::Grub.trial(&booted).unwrap();
        let target = target.as_deref();
        assert_eq!((counter, target), (Some(3), Some("sha256:bbbb")));
        assert_eq!(assess(counter, target, "sha256:bbbb"), Assessment::TrialInProgress);
        let fell_back = Assessment::FellBack { target: "sha256:bbbb".into() };
        assert_eq!(assess(counter, target, "sha256:aaaa"), fell_back);
        assert_eq!(assess(Some(-1), target, "sha256:bbbb"), Assessment::Exhausted { target: "sha256:bbbb".into() });
    }

    #[test]
    fn setup_recognises_the_block_the_former_binary_wrote_and_adds_none() {
        let root = paths::TestRoot::new("grub-setup");
        paths::set_legacy(Some("agenticlinux-bootguard".into()));
        armed_by_former_binary(&root);
        let before = root.get("/boot/grub2/custom.cfg").unwrap();
        assert!(snippet_present());
        setup().unwrap();
        assert_eq!(root.get("/boot/grub2/custom.cfg").unwrap(), before);
        // Even if the presence check were bypassed, merging adds nothing.
        assert_eq!(state::merge_custom_cfg(&before, &paths::grub_block_name()), before);
    }

    #[test]
    fn setup_installs_a_block_the_former_binary_would_recognise() {
        let root = paths::TestRoot::new("grub-fresh");
        paths::set_legacy(Some("agenticlinux-bootguard".into()));
        root.put("/boot/grub2/grub.cfg", SOURCES);
        root.put("/boot/grub2/custom.cfg", "set foo=bar\n");
        setup().unwrap();
        assert_eq!(root.get("/boot/grub2/custom.cfg").unwrap(), format!("set foo=bar\n{LEGACY_BLOCK}"));
        setup().unwrap();
        assert_eq!(root.get("/boot/grub2/custom.cfg").unwrap().matches("# BEGIN").count(), 1);
    }

    #[test]
    fn without_a_former_name_the_block_carries_our_name() {
        let root = paths::TestRoot::new("grub-plain");
        root.put("/boot/grub2/grub.cfg", SOURCES);
        setup().unwrap();
        let cfg = root.get("/boot/grub2/custom.cfg").unwrap();
        assert!(cfg.starts_with("# BEGIN bootguard v1\n# bootguard: count boot attempts"), "{cfg}");
        assert!(cfg.ends_with("# END bootguard\n") && !cfg.contains("agenticlinux"));
        assert!(snippet_present());
    }

    #[test]
    fn arming_names_the_cause_when_boot_is_not_the_boot_directory() {
        let root = paths::TestRoot::new("grub-no-boot");
        root.put("/boot/EFI/fedora/grub.cfg", SOURCES); // what an ESP mounted on /boot holds
        let e = arm("sha256:cccc", 3).unwrap_err();
        assert!(e.contains("/boot is not the boot directory") && e.contains("systemctl mask boot.automount"), "{e}");
        assert!(!root.path("/boot/grub2").exists());
    }

    #[test]
    fn arming_and_clearing_use_the_variables_the_former_binary_reads() {
        let root = paths::TestRoot::new("grub-arm");
        paths::set_legacy(Some("agenticlinux-bootguard".into()));
        armed_by_former_binary(&root);
        clear_trial().unwrap();
        let env = read_env().unwrap();
        assert!([V_COUNTER, V_TARGET, V_FALLBACK].iter().all(|k| env.get(k).is_none()));
        assert_eq!(env.get("boot_success"), Some("1"));
        arm("sha256:cccc", 3).unwrap();
        let env = read_env().unwrap();
        assert_eq!((env.get("bg_counter"), env.get("bg_target"), env.get("fallback")), (Some("3"), Some("sha256:cccc"), Some("1")));
    }
}
