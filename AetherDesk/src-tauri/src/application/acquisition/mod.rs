//! Explicit state machine and per-AppID job registry for `.lua` and
//! `.manifest` acquisitions (Store downloads, version switches, manifest repair).

pub mod cancel;
pub mod registry;
pub mod state;

pub use cancel::{is_cancelled_error, CancelToken, CANCELLED_ERROR};
pub use registry::{global_registry, AcquisitionJob, AcquisitionRegistry};
pub use state::{
    AcquisitionKind, AcquisitionPhase, AcquisitionProvider, AcquisitionSnapshot,
    ACQUISITION_STATE_EVENT,
};
