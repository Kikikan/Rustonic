//! Request parameters from the query and from form bodies. A name may repeat.

use super::error::ApiError;

/// Every parameter in the order the client sent it, query first.
#[derive(Debug, Default)]
pub struct Params(Vec<(String, String)>);

impl Params {
    /// Reads the query string and, for form posts, the body.
    pub fn parse(query: Option<&str>, form: Option<&[u8]>) -> Self {
        let query = query.unwrap_or_default().as_bytes();
        let pairs =
            form_urlencoded::parse(query).chain(form_urlencoded::parse(form.unwrap_or_default()));
        Self(
            pairs
                .map(|(name, value)| (name.into_owned(), value.into_owned()))
                .collect(),
        )
    }

    /// The first value, if the parameter was sent at all.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// The first value, or error 10 if it is missing or empty.
    pub fn required(&self, name: &str) -> Result<&str, ApiError> {
        self.get(name)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ApiError::missing(name))
    }

    /// A whole number that is not negative, or `None` if it was not sent.
    pub fn number(&self, name: &str) -> Result<Option<i64>, ApiError> {
        match self.get(name) {
            None | Some("") => Ok(None),
            Some(text) => text
                .trim()
                .parse::<i64>()
                .ok()
                .filter(|&number| number >= 0)
                .map(Some)
                .ok_or_else(|| ApiError::generic(format!("Invalid value for {name}: {text}"))),
        }
    }

    /// A count or an offset: the default if it was not sent, and at most `max`.
    pub fn limited(&self, name: &str, default: i64, max: i64) -> Result<i64, ApiError> {
        Ok(self.number(name)?.unwrap_or(default).min(max))
    }

    pub fn all(&self, name: &str) -> impl Iterator<Item = &str> {
        self.0
            .iter()
            .filter(move |(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn boolean(&self, name: &str) -> Result<Option<bool>, ApiError> {
        match self.get(name) {
            None => Ok(None),
            Some("true" | "1") => Ok(Some(true)),
            Some("false" | "0") => Ok(Some(false)),
            Some(_) => Err(ApiError::generic(format!("Invalid value for {name}."))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_and_form_are_merged_and_names_repeat() {
        let params = Params::parse(
            Some("songId=1&songId=2&name=a%20b+c"),
            Some(b"songId=3&apiKey=k%2By&empty="),
        );
        assert_eq!(params.all("songId").collect::<Vec<_>>(), ["1", "2", "3"]);
        assert_eq!(params.get("songId"), Some("1"));
        assert_eq!(params.get("name"), Some("a b c"));
        assert_eq!(params.get("apiKey"), Some("k+y"));
        assert_eq!(params.get("empty"), Some(""));
        assert!(params.has("empty"));
        assert!(!params.has("missing"));
        assert_eq!(params.required("name").unwrap(), "a b c");
        assert_eq!(params.required("empty").unwrap_err().code, 10);
        assert_eq!(params.required("missing").unwrap_err().code, 10);
    }

    #[test]
    fn numbers_are_whole_not_negative_and_limited() {
        let params = Params::parse(Some("a=5&b=-1&c=x&d=&e=900&f=%205"), None);
        assert_eq!(params.number("a").unwrap(), Some(5));
        assert_eq!(params.number("missing").unwrap(), None);
        assert_eq!(params.number("d").unwrap(), None);
        assert_eq!(params.number("f").unwrap(), Some(5));
        assert_eq!(params.number("b").unwrap_err().code, 0);
        assert_eq!(params.number("c").unwrap_err().code, 0);
        assert_eq!(params.limited("e", 10, 500).unwrap(), 500);
        assert_eq!(params.limited("missing", 10, 500).unwrap(), 10);
        assert_eq!(params.limited("a", 10, 500).unwrap(), 5);
    }

    #[test]
    fn nothing_sent_means_no_parameters() {
        let params = Params::parse(None, None);
        assert_eq!(params.get("f"), None);
        assert_eq!(params.all("f").count(), 0);
    }
}
