//! Checks answers against the OpenSubsonic API description in `tests/schema/openapi.json`.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex};

use jsonschema::Validator;
use serde_json::{Value, json};

static SPEC: LazyLock<Value> = LazyLock::new(|| {
    let text = include_str!("../schema/openapi.json");
    serde_json::from_str(text).expect("the pinned schema is JSON")
});

/// The names of all documented methods.
pub fn methods() -> BTreeSet<String> {
    let paths = SPEC["paths"].as_object().unwrap();
    let name = |path: &String| path.strip_prefix("/rest/").unwrap().to_owned();
    paths.keys().map(name).collect()
}

static VALIDATORS: LazyLock<Mutex<HashMap<String, Arc<Validator>>>> = LazyLock::new(Mutex::default);

/// The schema of a method's answer, such as `GetAlbumResponse` for `getAlbum`.
fn schema_name(method: &str) -> String {
    let mut chars = method.chars();
    let name = match chars.next() {
        Some(first) => format!("{}{}Response", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    };
    if SPEC["components"]["schemas"].get(&name).is_some() {
        name
    } else {
        "SubsonicResponse".to_owned()
    }
}

fn validator(name: &str) -> Arc<Validator> {
    let mut validators = VALIDATORS.lock().unwrap();
    let validator = validators.entry(name.to_owned()).or_insert_with(|| {
        let schema = json!({
            "$ref": format!("#/components/schemas/{name}"),
            "components": SPEC["components"],
        });
        Arc::new(jsonschema::validator_for(&schema).expect("the pinned schema compiles"))
    });
    Arc::clone(validator)
}

/// Panics with every problem if the whole JSON answer does not match its method's schema.
pub fn check(method: &str, answer: &Value) {
    check_part(&schema_name(method), answer);
}

/// The same for a part of an answer, for methods whose schema has no name of its own.
pub fn check_part(name: &str, answer: &Value) {
    let validator = validator(name);
    let problems: Vec<String> = validator
        .iter_errors(answer)
        .map(|error| format!("{} at {}", error, error.instance_path()))
        .collect();
    assert!(
        problems.is_empty(),
        "the answer does not match {name}:\n{}\n{answer:#}",
        problems.join("\n")
    );
}

#[test]
fn schema_names_follow_the_methods() {
    assert_eq!(schema_name("getAlbum"), "GetAlbumResponse");
    assert_eq!(schema_name("search3"), "Search3Response");
    assert_eq!(schema_name("search"), "SearchResponse");
    assert_eq!(schema_name("ping"), "SubsonicResponse");
}

#[test]
fn wrong_answers_are_found() {
    let album = json!({"subsonic-response": {
        "status": "ok", "version": "1.16.1", "type": "rustonic", "serverVersion": "0",
        "openSubsonic": true,
        "album": {"id": "al-1", "name": "A", "songCount": 1, "duration": 1,
                  "created": "2026-01-01T00:00:00Z", "song": []}
    }});
    check("getAlbum", &album);
    let mut broken = album.clone();
    broken["subsonic-response"]["album"]["songCount"] = json!("one");
    let result = std::panic::catch_unwind(|| check("getAlbum", &broken));
    assert!(result.is_err());
}
