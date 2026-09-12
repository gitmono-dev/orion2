use std::fs;
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde_json::Value;

pub fn read_fixture(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(relative);
    fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

pub fn fixture_json(relative: &str) -> Value {
    serde_json::from_str(&read_fixture(relative))
        .unwrap_or_else(|err| panic!("parse {relative}: {err}"))
}

pub fn fixture_value<T: DeserializeOwned>(relative: &str) -> T {
    serde_json::from_value(fixture_json(relative))
        .unwrap_or_else(|err| panic!("decode {relative}: {err}"))
}
