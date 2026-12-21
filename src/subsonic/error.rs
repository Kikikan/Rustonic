//! Subsonic errors. They are answered with HTTP 200, like every Subsonic response.

use super::response::{Element, envelope};

#[derive(Debug)]
pub struct ApiError {
    pub code: i64,
    pub message: String,
    /// A page that explains what to do, as a full URL.
    pub help_url: Option<String>,
}

impl ApiError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            help_url: None,
        }
    }

    pub fn with_help(mut self, url: String) -> Self {
        self.help_url = Some(url);
        self
    }

    /// Code 0.
    pub fn generic(message: impl Into<String>) -> Self {
        Self::new(0, message)
    }

    /// Code 10.
    pub fn missing(parameter: &str) -> Self {
        Self::new(10, format!("Required parameter is missing: {parameter}"))
    }

    /// Code 50.
    pub fn not_allowed(message: impl Into<String>) -> Self {
        Self::new(50, message)
    }

    /// Code 70.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(70, message)
    }

    /// The complete `subsonic-response` for this error.
    pub fn response(&self) -> Element {
        let error = Element::new()
            .attribute("code", self.code)
            .attribute("message", self.message.as_str())
            .optional("helpUrl", self.help_url.clone());
        envelope(false).child("error", error)
    }
}
