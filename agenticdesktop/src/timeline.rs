//! The phases of one start, in milliseconds since the cycle began. Phases are marked from several
//! threads; the first mark of a phase wins, so a later one (a re-bound forwarder) changes nothing.

use crate::model::StartTiming;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Cold,
    Warm,
    Adopted,
    Legacy,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Cold => "cold",
            Kind::Warm => "warm",
            Kind::Adopted => "adopted",
            Kind::Legacy => "legacy",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Timeline(Arc<Mutex<Inner>>);

#[derive(Debug)]
struct Inner {
    start: Instant,
    t: StartTiming,
}

impl Timeline {
    pub fn new(start: Instant, kind: Kind) -> Self {
        Self(Arc::new(Mutex::new(Inner {
            start,
            t: StartTiming {
                kind: kind.name().into(),
                ..Default::default()
            },
        })))
    }

    pub fn set_kind(&self, kind: Kind) {
        self.0.lock().unwrap().t.kind = kind.name().into();
    }

    /// Records `phase` now unless it has a time already; logs the line when it is new.
    pub fn mark(&self, phase: &str) {
        self.set(phase, None);
    }

    /// Records `phase` as having ended `took` after the start.
    pub fn mark_at(&self, phase: &str, took: std::time::Duration) {
        self.set(phase, Some(took));
    }

    /// The time is read under the lock that stores it, so marks made in turn get times in that order.
    fn set(&self, phase: &str, at: Option<std::time::Duration>) {
        let mut g = self.0.lock().unwrap();
        let at = at.unwrap_or_else(|| g.start.elapsed());
        let ms = u64::try_from(at.as_millis()).unwrap_or(u64::MAX);
        let slot = match phase {
            "power_off" => &mut g.t.power_off_ms,
            "vm_found" => &mut g.t.vm_found_ms,
            "pulled" => &mut g.t.pulled_ms,
            "vm_up" => &mut g.t.vm_up_ms,
            "provisioned" => &mut g.t.provisioned_ms,
            "ssh_ok" => &mut g.t.ssh_ok_ms,
            "forwarders_ready" => &mut g.t.forwarders_ready_ms,
            "podman_answers" => &mut g.t.podman_answers_ms,
            "gateway_answers" => &mut g.t.gateway_answers_ms,
            "ready" => &mut g.t.ready_ms,
            _ => return,
        };
        if slot.is_none() {
            *slot = Some(ms);
            let kind = g.t.kind.clone();
            drop(g);
            crate::info!("timing: {phase} at {ms} ms ({kind} start)");
        }
    }

    pub fn snapshot(&self) -> StartTiming {
        self.0.lock().unwrap().t.clone()
    }
}

/// `vm found 3 ms, vm up 1812 ms, ...`: the phases that were reached, for the CLI.
pub fn summary(t: &StartTiming) -> String {
    let phases = [
        ("power off", t.power_off_ms),
        ("vm found", t.vm_found_ms),
        ("pulled", t.pulled_ms),
        ("vm up", t.vm_up_ms),
        ("provisioned", t.provisioned_ms),
        ("ssh ok", t.ssh_ok_ms),
        ("forwarders ready", t.forwarders_ready_ms),
        ("podman answers", t.podman_answers_ms),
        ("gateway answers", t.gateway_answers_ms),
        ("ready", t.ready_ms),
    ];
    let parts: Vec<String> = phases
        .iter()
        .filter_map(|(name, ms)| ms.map(|ms| format!("{name} {ms} ms")))
        .collect();
    format!("{} start: {}", t.kind, parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_phase_keeps_its_first_time_and_unknown_names_are_ignored() {
        let tl = Timeline::new(Instant::now(), Kind::Warm);
        tl.mark_at("vm_found", Duration::from_millis(3));
        tl.mark_at("vm_up", Duration::from_millis(30));
        tl.mark_at("vm_up", Duration::from_millis(50));
        tl.mark("no such phase");
        let t = tl.snapshot();
        assert_eq!(t.vm_found_ms, Some(3));
        assert_eq!(t.vm_up_ms, Some(30));
        assert_eq!(t.kind, "warm");
        assert_eq!(t.ready_ms, None);
    }

    #[test]
    fn marks_from_other_threads_land_in_one_record() {
        let tl = Timeline::new(Instant::now(), Kind::Cold);
        let a = tl.clone();
        std::thread::spawn(move || a.mark("podman_answers"))
            .join()
            .unwrap();
        tl.mark("gateway_answers");
        let t = tl.snapshot();
        assert!(t.podman_answers_ms.is_some() && t.gateway_answers_ms.is_some());
    }

    #[test]
    fn the_summary_lists_only_the_phases_reached() {
        let t = StartTiming {
            kind: "adopted".into(),
            vm_found_ms: Some(3),
            ready_ms: Some(140),
            ..Default::default()
        };
        assert_eq!(summary(&t), "adopted start: vm found 3 ms, ready 140 ms");
    }

    #[test]
    fn the_timing_json_round_trips_and_old_files_have_none() {
        let t = StartTiming {
            kind: "cold".into(),
            ready_ms: Some(9),
            ..Default::default()
        };
        let back: StartTiming = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        assert_eq!(back, t);
        let old: crate::model::StatusFile = serde_json::from_str(r#"{"state":"ready"}"#).unwrap();
        assert_eq!(old.timing, None);
    }
}
