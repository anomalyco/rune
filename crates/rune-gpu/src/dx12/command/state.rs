//! Explicit DX12 command-encoding (`EncodingState`, `ListState`) and vendor-aware
//! `ID3D12CommandAllocator` spike-cooldown (`AllocatorTrimState`) state machines.

const NVIDIA_VENDOR_ID: u32 = 0x10DE;
const INTEL_VENDOR_ID: u32 = 0x8086;
const LIST_SPIKE_MIN: u32 = 12;
const LIST_SHRINK_FACTOR: u32 = 2;
const COMMAND_SPIKE_MIN: u32 = 512;
const COMMAND_SHRINK_FACTOR: u32 = 4;
const COOLDOWN_RESETS: u32 = 16;

/// Explicit command-list open/closed state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListState {
    Closed,
    Open,
}

/// Explicit deferred-open encoding state machine preventing empty-pass `Reset` pushbuffer commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncodingState {
    Idle,
    Lazy,
    BarriersOnly,
    Active,
    Failed,
}

/// Events driving [`EncodingState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncodingEvent {
    Begin,
    QueueBarrier,
    RecordCommand,
    Finish,
    Fail,
    Reset,
}

/// Effect returned by [`EncodingState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncodingEffect {
    None,
    OpenListAndFlushBarriers,
    CloseList,
    SkipEmpty,
}

impl EncodingState {
    pub fn step(&mut self, event: EncodingEvent) -> EncodingEffect {
        match (*self, event) {
            (Self::Idle, EncodingEvent::Begin) => {
                *self = Self::Lazy;
                EncodingEffect::None
            }
            (Self::Lazy, EncodingEvent::QueueBarrier) => {
                *self = Self::BarriersOnly;
                EncodingEffect::None
            }
            (Self::BarriersOnly | Self::Active, EncodingEvent::QueueBarrier) => EncodingEffect::None,
            (Self::Lazy | Self::BarriersOnly, EncodingEvent::RecordCommand) => {
                *self = Self::Active;
                EncodingEffect::OpenListAndFlushBarriers
            }
            (Self::Active, EncodingEvent::RecordCommand) => EncodingEffect::None,
            (Self::Active, EncodingEvent::Finish) => {
                *self = Self::Idle;
                EncodingEffect::CloseList
            }
            (Self::BarriersOnly, EncodingEvent::Finish) => {
                // Barrier-only submissions still flush queued resource transitions.
                *self = Self::Idle;
                EncodingEffect::OpenListAndFlushBarriers
            }
            (Self::Idle | Self::Lazy | Self::Failed, EncodingEvent::Finish) => {
                *self = Self::Idle;
                EncodingEffect::SkipEmpty
            }
            (_, EncodingEvent::Fail) => {
                *self = Self::Failed;
                EncodingEffect::None
            }
            (_, EncodingEvent::Reset) => {
                *self = Self::Idle;
                EncodingEffect::None
            }
            _ => EncodingEffect::None,
        }
    }
}

/// Per-submission recorded workload counters for allocator trimming.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubmissionStats {
    pub lists: u32,
    pub commands: u32,
}

/// Observed peak command-allocator workload.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AllocatorPeak {
    pub lists: u32,
    pub commands: u32,
}

impl AllocatorPeak {
    pub fn observe(self, sub: SubmissionStats) -> Self {
        Self {
            lists: self.lists.max(sub.lists),
            commands: self.commands.max(sub.commands),
        }
    }

    pub fn is_cooled_by(self, sub: SubmissionStats) -> bool {
        let lists_spiked = self.lists >= LIST_SPIKE_MIN;
        let cmds_spiked = self.commands >= COMMAND_SPIKE_MIN;
        if !lists_spiked && !cmds_spiked {
            return false;
        }
        let lists_cool = !lists_spiked || sub.lists <= self.lists / LIST_SHRINK_FACTOR;
        let cmds_cool = !cmds_spiked || sub.commands <= self.commands / COMMAND_SHRINK_FACTOR;
        lists_cool && cmds_cool
    }
}

/// Vendor-aware `ID3D12CommandAllocator` spike-cooldown state machine.
///
/// Disabled on NVIDIA (`0x10DE`) and Intel (`0x8086`) where allocator churn stalls WDDM/WC32;
/// active with a 16-reset cooldown on AMD/WARP so transient spikes release peak driver slabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocatorTrimState {
    Disabled,
    Steady { peak: AllocatorPeak },
    Cooling { peak: AllocatorPeak, cool_resets: u32 },
    Recreating { peak: AllocatorPeak },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocatorTrimEvent {
    Reset(SubmissionStats),
    Recreated,
    RecreateFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocatorTrimEffect {
    ResetInPlace,
    RecreateAllocator,
    None,
}

impl AllocatorTrimState {
    pub fn for_vendor(vendor_id: u32) -> Self {
        if matches!(vendor_id, NVIDIA_VENDOR_ID | INTEL_VENDOR_ID) {
            Self::Disabled
        } else {
            Self::Steady {
                peak: AllocatorPeak::default(),
            }
        }
    }

    pub fn step(&mut self, event: AllocatorTrimEvent) -> AllocatorTrimEffect {
        match (*self, event) {
            (Self::Disabled, AllocatorTrimEvent::Reset(_)) => AllocatorTrimEffect::ResetInPlace,
            (Self::Disabled, _) => AllocatorTrimEffect::None,
            (Self::Steady { peak }, AllocatorTrimEvent::Reset(sub)) => {
                let peak = peak.observe(sub);
                if peak.is_cooled_by(sub) {
                    *self = Self::Cooling {
                        peak,
                        cool_resets: 1,
                    };
                } else {
                    *self = Self::Steady { peak };
                }
                AllocatorTrimEffect::ResetInPlace
            }
            (Self::Cooling { peak, cool_resets }, AllocatorTrimEvent::Reset(sub)) => {
                let peak = peak.observe(sub);
                if peak.is_cooled_by(sub) {
                    let next = cool_resets.saturating_add(1);
                    if next >= COOLDOWN_RESETS {
                        *self = Self::Recreating { peak };
                        return AllocatorTrimEffect::RecreateAllocator;
                    }
                    *self = Self::Cooling {
                        peak,
                        cool_resets: next,
                    };
                } else {
                    *self = Self::Steady { peak };
                }
                AllocatorTrimEffect::ResetInPlace
            }
            (Self::Recreating { .. }, AllocatorTrimEvent::Recreated) => {
                *self = Self::Steady {
                    peak: AllocatorPeak::default(),
                };
                AllocatorTrimEffect::None
            }
            (Self::Recreating { peak }, AllocatorTrimEvent::RecreateFailed) => {
                *self = Self::Steady { peak };
                AllocatorTrimEffect::ResetInPlace
            }
            _ => AllocatorTrimEffect::None,
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocator_trim_state_disabled_on_nvidia_and_intel_and_cools_on_amd_warp() {
        let mut nv = AllocatorTrimState::for_vendor(NVIDIA_VENDOR_ID);
        assert_eq!(nv, AllocatorTrimState::Disabled);
        assert_eq!(
            nv.step(AllocatorTrimEvent::Reset(SubmissionStats { lists: 20, commands: 1000 })),
            AllocatorTrimEffect::ResetInPlace
        );

        let intel = AllocatorTrimState::for_vendor(INTEL_VENDOR_ID);
        assert_eq!(intel, AllocatorTrimState::Disabled);

        let mut warp = AllocatorTrimState::for_vendor(0x1414);
        assert_eq!(
            warp.step(AllocatorTrimEvent::Reset(SubmissionStats { lists: 16, commands: 800 })),
            AllocatorTrimEffect::ResetInPlace
        );
        for _ in 0..(COOLDOWN_RESETS - 1) {
            assert_eq!(
                warp.step(AllocatorTrimEvent::Reset(SubmissionStats { lists: 2, commands: 50 })),
                AllocatorTrimEffect::ResetInPlace
            );
        }
        assert_eq!(
            warp.step(AllocatorTrimEvent::Reset(SubmissionStats { lists: 2, commands: 50 })),
            AllocatorTrimEffect::RecreateAllocator
        );
        assert_eq!(warp.step(AllocatorTrimEvent::Recreated), AllocatorTrimEffect::None);
    }

    #[test]
    fn encoding_state_skips_empty_and_flushes_barriers() {
        let mut st = EncodingState::Idle;
        assert_eq!(st.step(EncodingEvent::Begin), EncodingEffect::None);
        assert_eq!(st.step(EncodingEvent::Finish), EncodingEffect::SkipEmpty);

        assert_eq!(st.step(EncodingEvent::Begin), EncodingEffect::None);
        assert_eq!(st.step(EncodingEvent::QueueBarrier), EncodingEffect::None);
        assert_eq!(st, EncodingState::BarriersOnly);
        assert_eq!(st.step(EncodingEvent::RecordCommand), EncodingEffect::OpenListAndFlushBarriers);
        assert_eq!(st, EncodingState::Active);
        assert_eq!(st.step(EncodingEvent::Finish), EncodingEffect::CloseList);
    }
}