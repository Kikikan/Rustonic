//! `ping`, `getLicense`, `getOpenSubsonicExtensions` and `tokenInfo`.

use crate::auth::rest::RestUser;

use super::response::{Element, envelope};

pub fn ping() -> Element {
    envelope(true)
}

/// Free software: always valid.
pub fn license() -> Element {
    envelope(true).child("license", Element::new().attribute("valid", true))
}

pub fn extensions(extensions: &[(&'static str, &[i64])]) -> Element {
    let list = extensions
        .iter()
        .map(|(name, versions)| {
            Element::new()
                .attribute("name", *name)
                .values("versions", versions.iter().map(|&v| v.into()).collect())
        })
        .collect();
    envelope(true).list("openSubsonicExtensions", list)
}

/// Whose key the app holds.
pub fn token_info(user: &RestUser) -> Element {
    envelope(true).child(
        "tokenInfo",
        Element::new().attribute("username", user.username()),
    )
}
