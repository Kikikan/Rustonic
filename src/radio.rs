//! What an internet radio station may contain. The addresses are only stored and shown: apps open
//! them, the server never does.

use reqwest::Url;

pub const MAX_NAME_LENGTH: usize = 100;
pub const MAX_URL_LENGTH: usize = 2000;

#[derive(Debug, PartialEq)]
pub struct Station {
    pub name: String,
    pub stream_url: String,
    pub homepage_url: Option<String>,
}

impl Station {
    /// Checks what an administrator entered. The error says what to correct.
    pub fn new(name: &str, stream_url: &str, homepage_url: &str) -> Result<Self, String> {
        let name = name.trim();
        if name.is_empty()
            || name.chars().count() > MAX_NAME_LENGTH
            || name.chars().any(char::is_control)
        {
            return Err(format!(
                "The station needs a name of 1 to {MAX_NAME_LENGTH} characters."
            ));
        }
        let homepage_url = match homepage_url.trim() {
            "" => None,
            text => Some(web_address(text, "homepage")?),
        };
        Ok(Self {
            name: name.to_owned(),
            stream_url: web_address(stream_url.trim(), "stream")?,
            homepage_url,
        })
    }
}

/// The address in its normal form. Only `http` and `https`, because other schemes, such as
/// `javascript`, could do harm in an app or on the administrator page.
fn web_address(text: &str, what: &str) -> Result<String, String> {
    Url::parse(text)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
        .map(String::from)
        .filter(|url| url.len() <= MAX_URL_LENGTH)
        .ok_or_else(|| {
            format!("The {what} address must be a valid URL that starts with http:// or https://.")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stations_need_a_name_and_web_addresses() {
        let station = Station::new(" Jazz ", " http://radio.example:8000/live?a=1&b=2 ", "");
        assert_eq!(
            station.unwrap(),
            Station {
                name: "Jazz".to_owned(),
                stream_url: "http://radio.example:8000/live?a=1&b=2".to_owned(),
                homepage_url: None,
            }
        );
        let station = Station::new("Jazz", "https://a.example/x", "HTTPS://b.example").unwrap();
        assert_eq!(station.homepage_url.as_deref(), Some("https://b.example/"));

        let long = format!("https://a.example/{}", "x".repeat(MAX_URL_LENGTH));
        for bad in [
            "",
            "radio",
            "/live",
            "//a.example/live",
            "ftp://a.example/live",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "http://",
            "http://a b/",
            "http://a.example:99999/",
            &long,
        ] {
            let error = Station::new("Jazz", bad, "").unwrap_err();
            assert!(error.contains("stream address"), "{bad}: {error}");
            if !bad.is_empty() {
                let error = Station::new("Jazz", "http://a.example", bad).unwrap_err();
                assert!(error.contains("homepage address"), "{bad}: {error}");
            }
        }
        for bad in ["", "  ", "a\nb", &"x".repeat(MAX_NAME_LENGTH + 1)] {
            assert!(Station::new(bad, "http://a.example", "").is_err(), "{bad}");
        }
    }
}
