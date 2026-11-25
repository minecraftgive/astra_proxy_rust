//! Update staging is serialized by the existing manager actor.
use super::*;

mod transactions;

#[derive(Default)]
pub(super) struct Updates {
    pub(super) status: astra_ipc::management::updates::UpdateStatus,
    tracking: bool,
}
