mod support;

use bitpart_csml::data::context::Context;
use bitpart_csml::data::csml_bot::CsmlBot;
use bitpart_csml::data::csml_flow::CsmlFlow;
use bitpart_csml::data::event::Event;
use bitpart_csml::data::{Interval, primitive::PrimitiveString};
use bitpart_csml::{interpret, load_components, validate_bot};
use std::collections::HashMap;

use crate::support::tools::message_to_json_value;

fn bot() -> CsmlBot {
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string("CSML/i18n/picker_bot.json").unwrap())
            .unwrap();
    let flows = json["flows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            CsmlFlow::new(
                f["id"].as_str().unwrap(),
                f["name"].as_str().unwrap(),
                f["content"].as_str().unwrap(),
                Vec::default(),
            )
        })
        .collect();

    CsmlBot::new(
        "picker-test",
        None,
        flows,
        Some(load_components().unwrap()),
        None,
        "Default",
        None,
        None,
        None,
        None,
        None,
    )
}

fn run(flow: &str, text: &str, current: HashMap<String, bitpart_csml::data::Literal>) -> String {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let msg = runtime.block_on(interpret(
        bot(),
        Context::new(current, HashMap::new(), None, None, "start", flow, None),
        Event::new("text", text, serde_json::json!({ "text": text })),
        None,
    ));
    message_to_json_value(msg).to_string()
}

#[test]
fn generated_multi_language_bot_validates() {
    let result = validate_bot(&bot());
    assert!(
        result.errors.as_ref().map_or(true, |e| e.is_empty()),
        "{:?}",
        result.errors
    );
}

#[test]
fn picker_lists_languages_by_endonym() {
    let out = run("Default", "hi", HashMap::new());
    assert!(out.contains("1. English"), "{out}");
    assert!(out.contains("2. Pseudo RTL"), "{out}");
}

#[test]
fn picker_goes_to_the_remembered_language() {
    let mut current = HashMap::new();
    current.insert(
        "language".to_owned(),
        PrimitiveString::get_literal("en", Interval::default()),
    );
    let out = run("Default", "hi", current);
    assert!(!out.contains("1. English"), "{out}");
}

#[test]
fn language_keyword_returns_to_the_picker() {
    let out = run("lang_en", "language", HashMap::new());
    assert!(out.contains("1. English"), "{out}");
}
