use crate::toplevel_capture::FixedCanvasFit;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MultiMonPolicy {
    /// Milestone 2 default: maintain one `ext_image_copy_capture_v1` session per output,
    /// pull frames ONLY from the active output, and force an IDR keyframe on switch.
    DynamicSingleEncoder { dwell_ms: u64 },
    /// Opt-in mode: pull frames from every tracked output simultaneously.
    RecordAllDisplays,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OutputSlot {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OutputSwitchDecision {
    pub from_output: String,
    pub to_output: String,
    pub monotonic_ns: u64,
    pub force_idr: bool,
    pub canvas_fit: FixedCanvasFit,
}

/// Coordinates multi-monitor native Wayland capture sessions so single-encoder dynamic
/// switching pulls frames strictly from the active output and requests an IDR keyframe on
/// every switch.
pub struct MultiMonCoordinator {
    policy: MultiMonPolicy,
    canvas_size: (u32, u32),
    slots: HashMap<String, OutputSlot>,
    active_output: String,
    pending_target: Option<(String, u64)>,
}

impl MultiMonCoordinator {
    pub fn new(
        policy: MultiMonPolicy,
        canvas_size: (u32, u32),
        outputs: Vec<(String, u32, u32)>,
        initial_active: &str,
    ) -> Self {
        let mut slots = HashMap::new();
        let mut chosen_active = initial_active.to_string();
        for (name, w, h) in outputs {
            if chosen_active.is_empty() {
                chosen_active = name.clone();
            }
            let active = name == chosen_active;
            slots.insert(
                name.clone(),
                OutputSlot {
                    name,
                    width: w.max(2),
                    height: h.max(2),
                    active,
                },
            );
        }
        Self {
            policy,
            canvas_size: (canvas_size.0.max(2), canvas_size.1.max(2)),
            slots,
            active_output: chosen_active,
            pending_target: None,
        }
    }

    pub fn active_output(&self) -> &str {
        &self.active_output
    }

    /// Returns true if the capture loop should pull frames from `output_name` on this tick.
    pub fn should_pull_output(&self, output_name: &str) -> bool {
        match self.policy {
            MultiMonPolicy::RecordAllDisplays => self.slots.contains_key(output_name),
            MultiMonPolicy::DynamicSingleEncoder { .. } => self.active_output == output_name,
        }
    }

    /// Feeds a cursor or focus observation onto `candidate_output` at `monotonic_ns`.
    /// Returns `Some(OutputSwitchDecision)` with `force_idr = true` once dwell elapses.
    pub fn observe_pointer_output(
        &mut self,
        candidate_output: &str,
        monotonic_ns: u64,
    ) -> Option<OutputSwitchDecision> {
        if !self.slots.contains_key(candidate_output) || candidate_output == self.active_output {
            self.pending_target = None;
            return None;
        }
        let dwell_ns = match self.policy {
            MultiMonPolicy::DynamicSingleEncoder { dwell_ms } => dwell_ms.saturating_mul(1_000_000),
            MultiMonPolicy::RecordAllDisplays => 0,
        };
        match &self.pending_target {
            Some((name, since_ns)) if name == candidate_output => {
                if monotonic_ns.saturating_sub(*since_ns) < dwell_ns {
                    return None;
                }
            }
            _ => {
                self.pending_target = Some((candidate_output.to_string(), monotonic_ns));
                if dwell_ns > 0 {
                    return None;
                }
            }
        }
        self.commit_switch(candidate_output, monotonic_ns)
    }

    /// Immediately switches active output (e.g. explicit `focusedmon>>` hotkey switch).
    pub fn force_switch_output(
        &mut self,
        target_output: &str,
        monotonic_ns: u64,
    ) -> Option<OutputSwitchDecision> {
        if !self.slots.contains_key(target_output) || target_output == self.active_output {
            return None;
        }
        self.pending_target = None;
        self.commit_switch(target_output, monotonic_ns)
    }

    fn commit_switch(
        &mut self,
        to_output: &str,
        monotonic_ns: u64,
    ) -> Option<OutputSwitchDecision> {
        let from_output = self.active_output.clone();
        if let Some(old) = self.slots.get_mut(&from_output) {
            old.active = false;
        }
        let (sw, sh) = {
            let slot = self.slots.get_mut(to_output)?;
            slot.active = true;
            (slot.width, slot.height)
        };
        self.active_output = to_output.to_string();
        self.pending_target = None;
        Some(OutputSwitchDecision {
            from_output,
            to_output: self.active_output.clone(),
            monotonic_ns,
            force_idr: true,
            canvas_fit: FixedCanvasFit::compute(self.canvas_size.0, self.canvas_size.1, sw, sh),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_single_encoder_pulls_only_active_output_and_forces_idr_on_dwell_switch() {
        let mut coord = MultiMonCoordinator::new(
            MultiMonPolicy::DynamicSingleEncoder { dwell_ms: 180 },
            (2560, 1440),
            vec![("DP-3".into(), 2560, 1440), ("eDP-1".into(), 1920, 1080)],
            "DP-3",
        );
        assert!(coord.should_pull_output("DP-3"));
        assert!(!coord.should_pull_output("eDP-1"));

        // Brief excursion (< 180ms) must not switch.
        assert!(coord
            .observe_pointer_output("eDP-1", 1_000_000_000)
            .is_none());
        assert!(coord
            .observe_pointer_output("eDP-1", 1_100_000_000)
            .is_none());
        assert_eq!(coord.active_output(), "DP-3");

        // Sustaining dwell >= 180ms switches active output and requests an IDR frame.
        let decision = coord.observe_pointer_output("eDP-1", 1_200_000_000);
        assert!(decision.is_some());
        if let Some(d) = decision {
            assert_eq!(d.from_output, "DP-3");
            assert_eq!(d.to_output, "eDP-1");
            assert!(d.force_idr);
            assert_eq!(d.canvas_fit.dst_w, 2560);
            assert_eq!(d.canvas_fit.dst_h, 1440);
        }
        assert!(!coord.should_pull_output("DP-3"));
        assert!(coord.should_pull_output("eDP-1"));
    }

    #[test]
    fn record_all_displays_policy_pulls_every_registered_output() {
        let coord = MultiMonCoordinator::new(
            MultiMonPolicy::RecordAllDisplays,
            (2560, 1440),
            vec![("DP-3".into(), 2560, 1440), ("eDP-1".into(), 1920, 1080)],
            "DP-3",
        );
        assert!(coord.should_pull_output("DP-3"));
        assert!(coord.should_pull_output("eDP-1"));
    }
}
