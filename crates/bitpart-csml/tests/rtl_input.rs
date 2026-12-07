mod support;

use bitpart_csml::data::context::Context;
use bitpart_csml::data::event::Event;
use std::collections::HashMap;

use crate::support::tools::{format_message, message_to_json_value};

fn reply(step: &str, text: &str) -> serde_json::Value {
    let msg = format_message(
        Event::new("text", text, serde_json::json!({ "text": text })),
        Context::new(
            HashMap::new(),
            HashMap::new(),
            None,
            None,
            step,
            "flow",
            None,
        ),
        "CSML/basic_test/rtl_input.csml",
    );
    message_to_json_value(msg)["messages"][0]["content"]["text"].clone()
}

#[test]
fn menu_choices_accept_arabic_indic_and_persian_digits() {
    assert_eq!(reply("menu_choice", "1"), "one");
    assert_eq!(reply("menu_choice", "\u{0661}"), "one");
    assert_eq!(reply("menu_choice", "\u{06F1}"), "one");
    assert_eq!(reply("menu_choice", "\u{200F}1 "), "one");
    assert_eq!(reply("menu_choice", "\u{0662}"), "other");
}

#[test]
fn keywords_ignore_direction_marks_spaces_and_vowel_marks() {
    assert_eq!(reply("keyword", "حذف"), "delete");
    assert_eq!(reply("keyword", "\u{200F}حذف "), "delete");
    assert_eq!(reply("keyword", "حَذف"), "delete");
    assert_eq!(reply("keyword", "خذف"), "other");
}

#[test]
fn lowercasing_works_beyond_ascii() {
    assert_eq!(reply("case_insensitive", "MENÚ"), "menu");
    assert_eq!(reply("case_insensitive", "menu"), "other");
}

#[test]
fn length_counts_characters() {
    assert_eq!(reply("length", "حذف"), "3");
    assert_eq!(reply("length", "abc"), "3");
}
