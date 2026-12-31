//! What Java's `UserDetails` holds about the current user besides its id, name and groups.

use std::sync::Arc;

/// The parts of `UserDetails` that queries compare other users with, as they were when the
/// session was authenticated.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserDetails {
    /// `getUserRoleLongIds()`.
    pub role_ids: Vec<i64>,
    /// `getAllAuthorities()`, sorted. Shared between the sessions with the same authorities.
    pub authorities: Arc<[String]>,
    /// `getManagedGroupLongIds()`.
    pub managed_group_ids: Vec<i64>,
    /// `getUserOrgUnitIds()`.
    pub org_units: Vec<String>,
    /// `getUserSearchOrgUnitIds()`: the user's own units when there are no search units.
    pub search_org_units: Vec<String>,
    /// `getUserDataOrgUnitIds()`: the user's own units when there are no data view units.
    pub data_org_units: Vec<String>,
}

impl UserDetails {
    /// `UserDetails#isSuper()`.
    pub fn is_super(&self) -> bool {
        self.authorities.iter().any(|a| a == "ALL")
    }
}
