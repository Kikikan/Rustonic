//! Starts the real server on a random port with a temporary database.

// The clippy.toml exception covers test functions, but not the helper functions here.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod api;
mod browse;
mod harness;
mod library;
mod personal;
mod provider;
mod schema;
mod scim;
mod sign_in;
mod startup;
mod streaming;
mod transcoding;
