//! One response tree, rendered as XML, JSON or JSONP.

use std::fmt::Write as _;

use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};

/// The Subsonic API version this server implements.
pub const API_VERSION: &str = "1.16.1";
const SERVER_TYPE: &str = "rustonic";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const NAMESPACE: &str = "http://subsonic.org/restapi";

/// A plain value: an attribute, or an item of a list of values.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Text(String),
    Integer(i64),
    Decimal(f64),
    Bool(bool),
}

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<String> for Value {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<i64> for Value {
    fn from(number: i64) -> Self {
        Self::Integer(number)
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Self::Decimal(value)
    }
}

enum Child {
    One(Element),
    /// An element with only text in XML, a plain value in JSON.
    Field(Value),
    /// Repeated elements in XML, an array in JSON. Empty stays `[]` in JSON.
    List(Vec<Element>),
    /// Repeated elements with text in XML, an array of values in JSON.
    Values(Vec<Value>),
}

/// An element with attributes, children and optional text, which JSON calls `value`.
#[derive(Default)]
pub struct Element {
    attributes: Vec<(&'static str, Value)>,
    children: Vec<(&'static str, Child)>,
    text: Option<String>,
}

impl Element {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attribute(mut self, name: &'static str, value: impl Into<Value>) -> Self {
        self.attributes.push((name, value.into()));
        self
    }

    /// Adds the attribute only if there is a value.
    pub fn optional(self, name: &'static str, value: Option<impl Into<Value>>) -> Self {
        match value {
            Some(value) => self.attribute(name, value),
            None => self,
        }
    }

    pub fn field(mut self, name: &'static str, value: impl Into<Value>) -> Self {
        self.children.push((name, Child::Field(value.into())));
        self
    }

    pub fn child(mut self, name: &'static str, element: Element) -> Self {
        self.children.push((name, Child::One(element)));
        self
    }

    pub fn list(mut self, name: &'static str, elements: Vec<Element>) -> Self {
        self.children.push((name, Child::List(elements)));
        self
    }

    pub fn values(mut self, name: &'static str, values: Vec<Value>) -> Self {
        self.children.push((name, Child::Values(values)));
        self
    }

    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }
}

/// The format a client asked for with `f`.
#[derive(Clone, Debug, PartialEq)]
pub enum Format {
    Xml,
    Json,
    /// JSON wrapped in a call of this function.
    Jsonp(String),
}

/// The `subsonic-response` element with its standard attributes.
pub fn envelope(ok: bool) -> Element {
    Element::new()
        .attribute("status", if ok { "ok" } else { "failed" })
        .attribute("version", API_VERSION)
        .attribute("type", SERVER_TYPE)
        .attribute("serverVersion", SERVER_VERSION)
        .attribute("openSubsonic", true)
}

/// Renders a complete `subsonic-response`.
pub fn render(root: &Element, format: &Format) -> Response {
    match format {
        Format::Xml => {
            let mut xml = String::from(r#"<?xml version="1.0" encoding="UTF-8"?>"#);
            write_xml(&mut xml, "subsonic-response", root, Some(NAMESPACE));
            ([(CONTENT_TYPE, "text/xml; charset=utf-8")], xml).into_response()
        }
        Format::Json => {
            let json = to_json(root);
            ([(CONTENT_TYPE, "application/json")], json).into_response()
        }
        Format::Jsonp(callback) => {
            let script = format!("{callback}({});", to_json(root));
            ([(CONTENT_TYPE, "application/javascript")], script).into_response()
        }
    }
}

/// Function names such as `handle` or `app.handle`. Nothing else may reach the script.
pub fn is_valid_callback(name: &str) -> bool {
    let identifier = |part: &str| {
        let mut chars = part.chars();
        chars
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_' || first == '$')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
    };
    name.len() <= 100 && name.split('.').all(identifier)
}

fn to_json(root: &Element) -> String {
    struct Root<'a>(&'a Element);

    impl Serialize for Root<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(Some(1))?;
            map.serialize_entry("subsonic-response", self.0)?;
            map.end()
        }
    }

    // Serializing these types into a string cannot fail.
    serde_json::to_string(&Root(root)).unwrap_or_default()
}

impl Serialize for Value {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Text(text) => serializer.serialize_str(text),
            Self::Integer(number) => serializer.serialize_i64(*number),
            Self::Decimal(number) => serializer.serialize_f64(*number),
            Self::Bool(value) => serializer.serialize_bool(*value),
        }
    }
}

impl Serialize for Element {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        for (name, value) in &self.attributes {
            map.serialize_entry(name, value)?;
        }
        for (name, child) in &self.children {
            match child {
                Child::One(element) => map.serialize_entry(name, element)?,
                Child::Field(value) => map.serialize_entry(name, value)?,
                Child::List(elements) => map.serialize_entry(name, &Seq(elements))?,
                Child::Values(values) => map.serialize_entry(name, &Seq(values))?,
            }
        }
        if let Some(text) = &self.text {
            map.serialize_entry("value", text)?;
        }
        map.end()
    }
}

struct Seq<'a, T>(&'a [T]);

impl<T: Serialize> Serialize for Seq<'_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for item in self.0 {
            seq.serialize_element(item)?;
        }
        seq.end()
    }
}

fn write_xml(out: &mut String, name: &str, element: &Element, namespace: Option<&str>) {
    out.push('<');
    out.push_str(name);
    if let Some(namespace) = namespace {
        let _ = write!(out, r#" xmlns="{namespace}""#);
    }
    for (attribute, value) in &element.attributes {
        let _ = write!(out, r#" {attribute}=""#);
        escape(out, &xml_text(value));
        out.push('"');
    }
    if element.children.is_empty() && element.text.is_none() {
        out.push_str("/>");
        return;
    }
    out.push('>');
    for (child_name, child) in &element.children {
        match child {
            Child::One(child) => write_xml(out, child_name, child, None),
            Child::Field(value) => {
                let _ = write!(out, "<{child_name}>");
                escape(out, &xml_text(value));
                let _ = write!(out, "</{child_name}>");
            }
            Child::List(children) => {
                for child in children {
                    write_xml(out, child_name, child, None);
                }
            }
            Child::Values(values) => {
                for value in values {
                    let _ = write!(out, "<{child_name}>");
                    escape(out, &xml_text(value));
                    let _ = write!(out, "</{child_name}>");
                }
            }
        }
    }
    if let Some(text) = &element.text {
        escape(out, text);
    }
    let _ = write!(out, "</{name}>");
}

fn xml_text(value: &Value) -> String {
    match value {
        Value::Text(text) => text.clone(),
        Value::Integer(number) => number.to_string(),
        Value::Decimal(number) => number.to_string(),
        Value::Bool(value) => value.to_string(),
    }
}

/// Escapes markup, and drops the control characters that XML 1.0 does not allow at all.
fn escape(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => {
                let _ = write!(out, "&#{};", u32::from(c));
            }
            c if c < ' ' || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Element {
        envelope(true)
            .child(
                "user",
                Element::new()
                    .attribute("username", "Ann & <Bob>")
                    .attribute("adminRole", false)
                    .optional("maxBitRate", None::<i64>)
                    .optional("folderCount", Some(2))
                    .values("folder", vec![1.into(), 3.into()]),
            )
            .list("empty", Vec::new())
            .list(
                "line",
                vec![Element::new().text("a\"b\u{1}"), Element::new().text("c\n")],
            )
    }

    fn body(response: Response) -> String {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let bytes = runtime
            .block_on(axum::body::to_bytes(response.into_body(), usize::MAX))
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[test]
    fn xml_has_attributes_children_lists_values_and_text() {
        let response = render(&sample(), &Format::Xml);
        assert_eq!(response.headers()[CONTENT_TYPE], "text/xml; charset=utf-8");
        let expected = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <subsonic-response xmlns=\"http://subsonic.org/restapi\" status=\"ok\" \
             version=\"1.16.1\" type=\"rustonic\" serverVersion=\"{SERVER_VERSION}\" \
             openSubsonic=\"true\">\
             <user username=\"Ann &amp; &lt;Bob&gt;\" adminRole=\"false\" folderCount=\"2\">\
             <folder>1</folder><folder>3</folder></user>\
             <line>a&quot;b</line><line>c&#10;</line>\
             </subsonic-response>"
        );
        assert_eq!(body(response), expected);
    }

    #[test]
    fn json_keeps_types_order_and_empty_lists() {
        let response = render(&sample(), &Format::Json);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        let expected = format!(
            r#"{{"subsonic-response":{{"status":"ok","version":"1.16.1","type":"rustonic","serverVersion":"{SERVER_VERSION}","openSubsonic":true,"user":{{"username":"Ann & <Bob>","adminRole":false,"folderCount":2,"folder":[1,3]}},"empty":[],"line":[{{"value":"a\"b\u0001"}},{{"value":"c\n"}}]}}}}"#
        );
        assert_eq!(body(response), expected);
    }

    #[test]
    fn jsonp_wraps_the_json() {
        let response = render(&envelope(false), &Format::Jsonp("app.done".to_owned()));
        assert_eq!(response.headers()[CONTENT_TYPE], "application/javascript");
        let text = body(response);
        assert!(text.starts_with(r#"app.done({"subsonic-response":{"status":"failed""#));
        assert!(text.ends_with("}});"));
    }

    #[test]
    fn only_plain_function_names_are_callbacks() {
        for good in ["a", "_x", "$", "jQuery123_456", "app.handle", "a.b.c"] {
            assert!(is_valid_callback(good), "{good}");
        }
        let long = "a".repeat(101);
        for bad in [
            "",
            "1a",
            "a.",
            ".a",
            "a..b",
            "a(b)",
            "a;alert(1)",
            "a b",
            "a-b",
            "a[0]",
            &long,
        ] {
            assert!(!is_valid_callback(bad), "{bad}");
        }
        assert!(is_valid_callback(&"a".repeat(100)));
    }
}
