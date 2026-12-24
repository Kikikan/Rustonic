//! Starts the real server on a random port with a temporary database.

// The clippy.toml exception covers test functions, but not the helper functions here.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod api;
mod backup;
mod browse;
mod endpoints;
mod folders;
mod harness;
mod info;
mod library;
mod listenbrainz;
mod lyrics;
mod online;
mod performance;
mod personal;
mod provider;
mod radio;
mod schema;
mod scim;
mod shares;
mod sign_in;
mod startup;
mod streaming;
mod transcoding;
