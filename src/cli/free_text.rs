//! Value parser for the free text options of `ledger`, whose text may begin
//! with `-`.

use clap::builder::{StringValueParser, TypedValueParser};
use clap::error::ErrorKind;
use clap::{Arg, Command, Error};
use std::ffi::OsStr;

/// Used with `allow_hyphen_values`, which makes an option take the next word
/// whatever it is. An option name of the command in that place means that the
/// value was forgotten.
#[derive(Clone, Debug, Default)]
pub struct FreeTextValueParser;

impl TypedValueParser for FreeTextValueParser {
    type Value = String;

    fn parse_ref(
        &self,
        cmd: &Command,
        arg: Option<&Arg>,
        value: &OsStr,
    ) -> Result<Self::Value, Error> {
        let text = StringValueParser::new().parse_ref(cmd, arg, value)?;
        if !is_option_of(cmd, &text) {
            return Ok(text);
        }
        let option = arg.map(ToString::to_string).unwrap_or_default();
        Err(Error::raw(
            ErrorKind::InvalidValue,
            format!(
                "a value is required for '{option}' but none was supplied ('{text}' is an option)\n"
            ),
        )
        .with_cmd(cmd))
    }
}

/// `--name`, `--name=value` or `-n` of this command, or `--`. Text with a space
/// is never taken for an option.
fn is_option_of(cmd: &Command, text: &str) -> bool {
    if text == "--" {
        return true;
    }
    if text.contains(char::is_whitespace) {
        return false;
    }
    let name = text.split_once('=').map_or(text, |(name, _)| name);
    cmd.get_arguments().any(|arg| {
        let long = name.strip_prefix("--");
        let short = name.strip_prefix('-');
        long.is_some_and(|long| arg.get_long() == Some(long))
            || arg
                .get_short()
                .is_some_and(|c| short.is_some_and(|s| s.len() == c.len_utf8() && s.starts_with(c)))
    })
}
