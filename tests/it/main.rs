//! Starts the real server on a random port with a temporary database.

// The clippy.toml exception covers test functions, but not the helper functions here.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod api;
mod harness;
mod provider;
mod sign_in;
mod startup;
