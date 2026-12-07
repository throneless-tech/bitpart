use crate::data::primitive::{PrimitiveString, PrimitiveType};
use crate::data::{Literal, Position};
use crate::error_format::*;

////////////////////////////////////////////////////////////////////////////////
// DATA STRUCTURE
////////////////////////////////////////////////////////////////////////////////

pub enum Integer {
    Int(i64),
    Float(f64),
}

////////////////////////////////////////////////////////////////////////////////
// PUBLIC FUNCTIONS
////////////////////////////////////////////////////////////////////////////////

// direction marks, isolates, embeddings and zero-width characters that RTL
// keyboards and copy-paste add without the user seeing them
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

pub fn number_text(text: &str) -> String {
    text.chars()
        .filter(|c| !is_invisible(*c))
        .map(|c| match c {
            '\u{0660}'..='\u{0669}' => char::from(b'0' + (c as u32 - 0x0660) as u8),
            '\u{06F0}'..='\u{06F9}' => char::from(b'0' + (c as u32 - 0x06F0) as u8),
            '\u{066B}' => '.',
            _ => c,
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

// folds spelling variants people treat as the same word, so keywords match
pub fn text_key(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;

    text.nfc()
        .filter(|c| {
            !is_invisible(*c)
                && !matches!(
                    c,
                    '\u{0591}'..='\u{05BD}'
                        | '\u{05BF}'
                        | '\u{05C1}'..='\u{05C2}'
                        | '\u{05C4}'..='\u{05C5}'
                        | '\u{05C7}'
                        | '\u{0610}'..='\u{061A}'
                        | '\u{0640}'
                        | '\u{064B}'..='\u{065F}'
                        | '\u{0670}'
                )
        })
        .map(|c| match c {
            '\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0671}' => '\u{0627}',
            '\u{0649}' | '\u{06CC}' => '\u{064A}',
            '\u{0629}' => '\u{0647}',
            '\u{06A9}' => '\u{0643}',
            _ => c,
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

pub fn eq_ignore_case(lhs: &str, rhs: &str) -> bool {
    text_key(lhs).to_lowercase() == text_key(rhs).to_lowercase()
}

pub fn get_integer(text: &str) -> Result<Integer, String> {
    let text = number_text(text);
    match (text.parse::<i64>(), text.parse::<f64>()) {
        (Ok(int), _) => Ok(Integer::Int(int)),
        (_, Ok(float)) => Ok(Integer::Float(float)),
        (..) => Err(ERROR_OPS.to_owned()),
    }
}

pub fn get_array(
    literal: Literal,
    flow_name: &str,
    error_message: String,
) -> Result<Vec<Literal>, ErrorInfo> {
    match literal.primitive.get_type() {
        PrimitiveType::PrimitiveString => {
            let string = Literal::get_value::<String>(
                &literal.primitive,
                flow_name,
                literal.interval.to_owned(),
                error_message,
            )?;

            Ok(PrimitiveString::get_array_char(
                string.to_owned(),
                literal.interval,
            ))
        }
        PrimitiveType::PrimitiveArray => Ok(Literal::get_value::<Vec<Literal>>(
            &literal.primitive,
            flow_name,
            literal.interval.to_owned(),
            error_message,
        )?
        .to_owned()),
        _ => Err(gen_error_info(
            Position::new(literal.interval, flow_name),
            error_message,
        )),
    }
}

pub fn check_division_by_zero_i64(lhs: i64, rhs: i64) -> Result<i64, String> {
    if rhs == 0 {
        return Err(ERROR_OPS_DIV_INT.to_owned());
    }

    Ok(lhs)
}

pub fn check_division_by_zero_f64(lhs: f64, rhs: f64) -> Result<f64, String> {
    if rhs == 0.0 {
        return Err(ERROR_OPS_DIV_FLOAT.to_owned());
    }

    Ok(lhs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_in_any_digits_and_with_marks_parse() {
        assert!(matches!(get_integer("\u{0663}"), Ok(Integer::Int(3))));
        assert!(matches!(
            get_integer("\u{06F1}\u{06F2}"),
            Ok(Integer::Int(12))
        ));
        assert!(matches!(get_integer("\u{200F}2 "), Ok(Integer::Int(2))));
        assert!(
            matches!(get_integer("\u{0661}\u{066B}\u{0665}"), Ok(Integer::Float(f)) if f == 1.5)
        );
        assert!(get_integer("two").is_err());
    }

    #[test]
    fn keys_ignore_marks_vowels_and_spelling_variants() {
        assert_eq!(text_key("\u{200F}حذف "), text_key("حذف"));
        assert_eq!(text_key("إلغاء"), text_key("الغاء"));
        assert_eq!(text_key("مساعدة"), text_key("مساعده"));
        assert_eq!(text_key("مُساعدة"), text_key("مساعدة"));
        assert_eq!(text_key("قائـمة"), text_key("قائمة"));
        assert_eq!(text_key("کمک"), text_key("كمك"));
        assert_eq!(text_key("یا"), text_key("يا"));
        assert_eq!(text_key("עֶזְרָה"), text_key("עזרה"));
        assert_eq!(text_key("me\u{0301}nu"), text_key("m\u{00E9}nu"));
        assert_ne!(text_key("حذف"), text_key("خذف"));
        assert_ne!(text_key("Menu"), text_key("menu"));
    }

    #[test]
    fn case_is_ignored_beyond_ascii() {
        assert!(eq_ignore_case("MENÚ", "menú"));
        assert!(eq_ignore_case(" Ayuda\u{200E}", "ayuda"));
        assert!(!eq_ignore_case("menu", "menú"));
    }
}
