//! Process-wide mutual-exclusion state machine for global mutations
//! (AetherDesk updates, AetherDLL operations, Steam client sync/downgrade, and
//! offline Steam repairs).
//!
//! All four operations touch overlapping filesystem or process boundaries and
//! may terminate Steam or exit AetherDesk. Keeping them behind a single atomic
//! state word eliminates asymmetric lock checks and check-then-acquire TOCTOU
//! windows.

use std::sync::atomic::{AtomicU8, Ordering};

const STATE_IDLE: u8 = 0;
const STATE_DESK_UPDATE: u8 = 1;
const STATE_DLL_OP: u8 = 2;
const STATE_STEAM_SYNC: u8 = 3;
const STATE_OFFLINE_REPAIR: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalOp {
    DeskUpdate,
    DllOp,
    SteamSync,
    OfflineRepair,
}

impl GlobalOp {
    const fn to_code(self) -> u8 {
        match self {
            Self::DeskUpdate => STATE_DESK_UPDATE,
            Self::DllOp => STATE_DLL_OP,
            Self::SteamSync => STATE_STEAM_SYNC,
            Self::OfflineRepair => STATE_OFFLINE_REPAIR,
        }
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            STATE_DESK_UPDATE => Some(Self::DeskUpdate),
            STATE_DLL_OP => Some(Self::DllOp),
            STATE_STEAM_SYNC => Some(Self::SteamSync),
            STATE_OFFLINE_REPAIR => Some(Self::OfflineRepair),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DeskUpdate => "desk_update",
            Self::DllOp => "dll_op",
            Self::SteamSync => "steam_sync",
            Self::OfflineRepair => "offline_repair",
        }
    }

    pub const fn display_label(self) -> &'static str {
        match self {
            Self::DeskUpdate => "an AetherDesk update",
            Self::DllOp => "an AetherDLL operation",
            Self::SteamSync => "a Steam client update/downgrade",
            Self::OfflineRepair => "a Steam offline repair",
        }
    }

    pub const fn conflict_message(self) -> &'static str {
        match self {
            Self::DeskUpdate => "An AetherDesk update is in progress. Wait for it to finish first.",
            Self::DllOp => "An AetherDLL operation is in progress. Wait for it to finish first.",
            Self::SteamSync => {
                "A Steam client update/downgrade is in progress. Wait for it to finish first."
            }
            Self::OfflineRepair => {
                "Another Steam repair is already in progress. Wait for it to finish."
            }
        }
    }
}

/// Atomic state machine enforcing that at most one [`GlobalOp`] runs at a time.
pub struct GlobalOpGate {
    state: AtomicU8,
}

impl GlobalOpGate {
    pub const fn new() -> Self {
        Self {
            state: AtomicU8::new(STATE_IDLE),
        }
    }

    pub fn active(&self) -> Option<GlobalOp> {
        GlobalOp::from_code(self.state.load(Ordering::Acquire))
    }

    #[cfg(test)]
    pub fn is_active(&self, op: GlobalOp) -> bool {
        self.active() == Some(op)
    }

    pub fn try_acquire<'a>(
        &'a self,
        op: GlobalOp,
        caller: &'static str,
    ) -> Result<GlobalOpGuard<'a>, GlobalOp> {
        match self.state.compare_exchange(
            STATE_IDLE,
            op.to_code(),
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                crate::desk_log_info!(
                    "lifecycle",
                    "sm=op_gate event=acquired from=idle to={} caller={}",
                    op.as_str(),
                    caller
                );
                Ok(GlobalOpGuard {
                    gate: self,
                    op,
                    caller,
                })
            }
            Err(current) => {
                let active = GlobalOp::from_code(current).unwrap_or(op);
                crate::desk_log_warn!(
                    "lifecycle",
                    "sm=op_gate event=rejected_conflict requested={} active={} caller={}",
                    op.as_str(),
                    active.as_str(),
                    caller
                );
                Err(active)
            }
        }
    }

    pub fn ensure_idle(&self, caller: &str) -> Result<(), String> {
        if let Some(active) = self.active() {
            crate::desk_log_warn!(
                "lifecycle",
                "sm=op_gate event=rejected_busy active={} caller={}",
                active.as_str(),
                caller
            );
            return Err(format!(
                "Cannot run {caller} while {} is in progress. Wait for it to finish first.",
                active.display_label()
            ));
        }
        Ok(())
    }
}

/// RAII token holding the [`GlobalOpGate`] slot until dropped.
#[derive(Debug)]
pub struct GlobalOpGuard<'a> {
    gate: &'a GlobalOpGate,
    op: GlobalOp,
    caller: &'static str,
}

impl std::fmt::Debug for GlobalOpGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlobalOpGate")
            .field("active", &self.active())
            .finish()
    }
}

impl Drop for GlobalOpGuard<'_> {
    fn drop(&mut self) {
        let _ = self.gate.state.compare_exchange(
            self.op.to_code(),
            STATE_IDLE,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        crate::desk_log_info!(
            "lifecycle",
            "sm=op_gate event=released from={} to=idle caller={}",
            self.op.as_str(),
            self.caller
        );
    }
}

static GLOBAL_OP_GATE: GlobalOpGate = GlobalOpGate::new();

#[cfg(test)]
pub(crate) static TEST_GLOBAL_OP_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn active() -> Option<GlobalOp> {
    GLOBAL_OP_GATE.active()
}

#[cfg(test)]
pub(crate) fn is_active(op: GlobalOp) -> bool {
    GLOBAL_OP_GATE.is_active(op)
}

pub(crate) fn try_acquire(
    op: GlobalOp,
    caller: &'static str,
) -> Result<GlobalOpGuard<'static>, String> {
    GLOBAL_OP_GATE
        .try_acquire(op, caller)
        .map_err(|active| active.conflict_message().to_string())
}

pub(crate) fn ensure_idle(caller: &str) -> Result<(), String> {
    GLOBAL_OP_GATE.ensure_idle(caller)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_all_cross_operation_conflicts_and_releases_on_drop() {
        let gate = GlobalOpGate::new();
        let ops = [
            GlobalOp::DeskUpdate,
            GlobalOp::DllOp,
            GlobalOp::SteamSync,
            GlobalOp::OfflineRepair,
        ];

        assert_eq!(gate.active(), None);
        assert!(gate.ensure_idle("test_idle").is_ok());

        for &first in &ops {
            let guard = gate
                .try_acquire(first, "test_first")
                .expect("idle gate must grant first op");
            assert_eq!(gate.active(), Some(first));
            assert!(gate.is_active(first));
            assert!(gate.ensure_idle("test_busy").is_err());

            for &second in &ops {
                let err = gate
                    .try_acquire(second, "test_second")
                    .expect_err("busy gate must reject every concurrent op");
                assert_eq!(err, first);
            }

            drop(guard);
            assert_eq!(gate.active(), None);
            assert!(!gate.is_active(first));
        }
    }

    #[test]
    fn releases_slot_on_panic_unwind() {
        let gate = GlobalOpGate::new();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = gate
                .try_acquire(GlobalOp::DeskUpdate, "panic_test")
                .expect("should acquire");
            panic!("simulated failure");
        }));
        assert!(outcome.is_err());
        assert_eq!(gate.active(), None);
        assert!(gate.try_acquire(GlobalOp::DllOp, "after_panic").is_ok());
    }
}
