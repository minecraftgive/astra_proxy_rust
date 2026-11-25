use serde::{Deserialize, Serialize};
use std::net::IpAddr;

pub const MAX_FAKE_IP_LOOKUP: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FakeIpMapping {
    pub address: IpAddr,
    /// None means no live mapping was found, never that an address range proves Fake-IP use.
    pub domain: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FakeIpLookupResponse {
    pub version: u16,
    pub boot_id: String,
    pub outcome: FakeIpLookupOutcome,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FakeIpLookupOutcome {
    Mappings(Vec<FakeIpMapping>),
    InvalidRequest(String),
    CoreChanged,
    Failed(String),
}
