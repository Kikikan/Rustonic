//! `startScan` and `getScanStatus`.

use crate::AppState;
use crate::auth::rest::RestUser;

use super::error::ApiError;
use super::response::{Element, envelope};

/// Only administrators may start a scan, because a scan of a large library takes a while.
pub fn start_scan(state: &AppState, user: &RestUser) -> Result<Element, ApiError> {
    if !user.is_admin() {
        return Err(ApiError::not_allowed(
            "Only administrators can start a scan.",
        ));
    }
    state.library.request_scan();
    // The scan starts a moment later, but apps expect to see it running.
    let (_, count) = state.library.status();
    Ok(status(true, count))
}

pub fn get_scan_status(state: &AppState) -> Element {
    let (scanning, count) = state.library.status();
    status(scanning, count)
}

fn status(scanning: bool, count: u64) -> Element {
    let count = i64::try_from(count).unwrap_or(i64::MAX);
    envelope(true).child(
        "scanStatus",
        Element::new()
            .attribute("scanning", scanning)
            .attribute("count", count),
    )
}
