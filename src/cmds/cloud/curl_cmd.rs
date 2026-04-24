//! Runs curl and applies a simple truncation with tee hint if the output is too long.

use crate::core::tee::force_tee_hint;
use crate::core::tracking;
use crate::core::{stream::exec_capture, utils::resolved_command};
use anyhow::{Context, Result};
use lazy_static::lazy_static;
use regex::Regex;

const MAX_RESPONSE_SIZE: usize = 500;

lazy_static! {
    static ref HTML_DETECT: Regex = Regex::new(r"(?i)^<!DOCTYPE\s+html|<html|<head|<body").unwrap();
    static ref SCRIPT_TAG: Regex = Regex::new(r"(?i)<script[^>]*>[\s\S]*?</script>").unwrap();
    static ref STYLE_TAG: Regex = Regex::new(r"(?i)<style[^>]*>[\s\S]*?</style>").unwrap();
    static ref HTML_TAG: Regex = Regex::new(r"<[^>]+>").unwrap();
    static ref HTML_ENTITY: Regex = Regex::new(r"&(amp|lt|gt|quot|apos);").unwrap();
    static ref MULTIPLE_SPACES: Regex = Regex::new(r"[ \t]+").unwrap();
    static ref MULTIPLE_NEWLINES: Regex = Regex::new(r"\n{3,}").unwrap();
}

pub fn run(args: &[String], verbose: u8) -> Result<i32> {
    let timer = tracking::TimedExecution::start();
    let mut cmd = resolved_command("curl");
    cmd.arg("-s");

    for arg in args {
        cmd.arg(arg);
    }

    if verbose > 0 {
        eprintln!("Running: curl -s {}", args.join(" "));
    }

    let result = exec_capture(&mut cmd).context("Failed to run curl")?;

    if !result.success() {
        let msg = if result.stderr.trim().is_empty() {
            result.stdout.trim().to_string()
        } else {
            result.stderr.trim().to_string()
        };
        eprintln!("FAILED: curl {}", msg);
        return Ok(result.exit_code);
    }

    let raw = result.stdout.clone();
    let result = filter_curl_output(&result.stdout);

    println!("{}", result.content);
    if let Some(hint) = &result.tee_hint {
        println!("{}", hint);
    }

    timer.track(
        &format!("curl {}", args.join(" ")),
        &format!("rtk curl {}", args.join(" ")),
        &raw,
        &result.content,
    );

    Ok(0)
}

fn filter_curl_output(raw: &str) -> FilterResult {
    let trimmed = raw.trim();
    let tee_hint = force_tee_hint(raw, "curl");

    let cleaned = if HTML_DETECT.is_match(trimmed) {
        clean_html(trimmed)
    } else {
        trimmed.to_string()
    };

    let content = if cleaned.len() >= MAX_RESPONSE_SIZE && tee_hint.is_some() {
        let mut end = MAX_RESPONSE_SIZE;
        while end > 0 && !cleaned.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}... ({} bytes total)", &cleaned[..end], cleaned.len())
    } else {
        cleaned
    };

    FilterResult { content, tee_hint }
}

fn clean_html(html: &str) -> String {
    let mut result = SCRIPT_TAG.replace_all(html, "").to_string();
    result = STYLE_TAG.replace_all(&result, "").to_string();
    result = HTML_ENTITY.replace_all(&result, |caps: &regex::Captures| {
        match caps.get(1).map(|m| m.as_str()) {
            Some("amp") => "&",
            Some("lt") => "<",
            Some("gt") => ">",
            Some("quot") => "\"",
            Some("apos") => "'",
            _ => caps.get(0).map(|m| m.as_str()).unwrap_or(""),
        }
    }).to_string();
    result = HTML_TAG.replace_all(&result, " ").to_string();
    result = MULTIPLE_SPACES.replace_all(&result, " ").to_string();
    result = MULTIPLE_NEWLINES.replace_all(&result, "\n\n").to_string();
    result.trim().to_string()
}

struct FilterResult {
    content: String,
    tee_hint: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_filter_curl_json_small_no_tee_hint() {
        let output = r#"{"r2Ready":true,"status":"ok"}"#;
        let result = filter_curl_output(output);
        assert_eq!(result.content, output);
        assert!(result.tee_hint.is_none());
    }

    #[test]
    fn test_filter_curl_non_json() {
        let output = "Hello, World!\nThis is plain text.";
        let result = filter_curl_output(output);
        assert_eq!(result.content, output);
    }

    #[test]
    fn test_filter_curl_long_output_truncated() {
        let long: String = "x".repeat(1000);
        let result = filter_curl_output(&long);
        assert!(result.content.starts_with('x'));
        assert!(result.content.contains("bytes total"));
    }

    #[test]
    fn test_clean_html_removes_script_tags() {
        let html = r#"<html><head><script>alert('hello');</script></head><body>Content</body></html>"#;
        let cleaned = clean_html(html);
        assert!(!cleaned.contains("script"));
        assert!(!cleaned.contains("alert"));
    }

    #[test]
    fn test_clean_html_removes_style_tags() {
        let html = r#"<html><head><style>body { color: red; }</style></head><body>Content</body></html>"#;
        let cleaned = clean_html(html);
        assert!(!cleaned.contains("style"));
    }

    #[test]
    fn test_decode_html_entities() {
        assert_eq!(clean_html("&amp;"), "&");
        assert_eq!(clean_html("&lt;"), "<");
        assert_eq!(clean_html("&gt;"), ">");
        assert_eq!(clean_html("&quot;"), "\"");
        assert_eq!(clean_html("&apos;"), "'");
    }

    #[test]
    fn test_clean_html_full_example() {
        let html = r#"<html><body><h1>Hello &amp; Welcome</h1><p>Test</p></body></html>"#;
        let cleaned = clean_html(html);
        assert!(cleaned.contains("Hello & Welcome"));
        assert!(cleaned.contains("Test"));
    }
}
