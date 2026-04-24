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
    static ref MULTIPLE_SPACES: Regex = Regex::new(r"[ \t]+").unwrap();
    static ref MULTIPLE_NEWLINES: Regex = Regex::new(r"\n{3,}").unwrap();
}

/// Not using run_filtered: on failure, curl can return HTML error pages (404, 500)
/// that the JSON schema filter would mangle. The early exit skips filtering entirely.
pub fn run(args: &[String], verbose: u8) -> Result<i32> {
    let timer = tracking::TimedExecution::start();
    let mut cmd = resolved_command("curl");
    cmd.arg("-s"); // Silent mode (no progress bar)

    for arg in args {
        cmd.arg(arg);
    }

    if verbose > 0 {
        eprintln!("Running: curl -s {}", args.join(" "));
    }

    let result = exec_capture(&mut cmd).context("Failed to run curl")?;

    // Early exit: don't feed HTTP error bodies (HTML 404 etc.) through JSON schema filter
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

    // Clean HTML content if detected
    let cleaned = if is_html(trimmed) {
        clean_html(trimmed)
    } else {
        trimmed.to_string()
    };

    // If the output is too long and we have a tee hint, truncate the output.
    let content = if cleaned.len() >= MAX_RESPONSE_SIZE && tee_hint.is_some() {
        let mut end = MAX_RESPONSE_SIZE;
        // Ensure we don't cut in the middle of a UTF-8 character.
        // .len() counts bytes, not chars.
        while end > 0 && !cleaned.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}... ({} bytes total)", &cleaned[..end], cleaned.len())
    } else {
        cleaned
    };

    FilterResult { content, tee_hint }
}

fn is_html(content: &str) -> bool {
    HTML_DETECT.is_match(content)
}

fn clean_html(html: &str) -> String {
    // Remove script tags and their content
    let without_scripts = SCRIPT_TAG.replace_all(html, "");
    
    // Remove style tags and their content
    let without_styles = STYLE_TAG.replace_all(&without_scripts, "");
    
    // Decode HTML entities
    let decoded = decode_html_entities(&without_styles);
    
    // Remove remaining HTML tags
    let without_tags = HTML_TAG.replace_all(&decoded, " ");
    
    // Normalize whitespace: multiple spaces to single, multiple newlines to max 2
    let normalized = MULTIPLE_SPACES.replace_all(&without_tags, " ");
    let normalized = MULTIPLE_NEWLINES.replace_all(&normalized, "\n\n");
    
    normalized.trim().to_string()
}

fn decode_html_entities(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    
    while let Some(c) = chars.next() {
        if c == '&' {
            let mut entity = String::new();
            let mut found_semicolon = false;
            
            while let Some(&next) = chars.peek() {
                if next == ';' {
                    chars.next();
                    found_semicolon = true;
                    break;
                }
                if next.is_whitespace() || next == '<' || next == '>' {
                    break;
                }
                entity.push(next);
                chars.next();
            }
            
            if found_semicolon {
                match entity.as_str() {
                    "amp" => result.push('&'),
                    "lt" => result.push('<'),
                    "gt" => result.push('>'),
                    "quot" => result.push('"'),
                    "apos" | "#39" => result.push('\''),
                    "nbsp" => result.push(' '),
                    "copy" => result.push('©'),
                    "reg" => result.push('®'),
                    "trade" => result.push('™'),
                    "hellip" => result.push('…'),
                    "mdash" => result.push('—'),
                    "ndash" => result.push('–'),
                    "ldquo" => result.push('"'),
                    "rdquo" => result.push('"'),
                    "lsquo" => result.push('\''),
                    "rsquo" => result.push('\''),
                    _ => {
                        if let Some(num) = entity.strip_prefix('#') {
                            if let Some(code) = parse_entity_code(num) {
                                if let Some(decoded) = std::char::from_u32(code) {
                                    result.push(decoded);
                                } else {
                                    result.push_str(&format!("&{};", entity));
                                }
                            } else {
                                result.push_str(&format!("&{};", entity));
                            }
                        } else {
                            result.push_str(&format!("&{};", entity));
                        }
                    }
                }
            } else {
                result.push('&');
                result.push_str(&entity);
            }
        } else {
            result.push(c);
        }
    }
    
    result
}

fn parse_entity_code(num: &str) -> Option<u32> {
    if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        num.parse::<u32>().ok()
    }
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
        assert!(result.content.contains("1000"));
        assert!(result.content.len() < 600);
    }

    #[test]
    fn test_filter_curl_multibyte_boundary() {
        let content = "a".repeat(499) + "é";
        let result = filter_curl_output(&content);
        assert!(result.content.contains("bytes total"));
        assert!(result.content.len() < 600);
    }

    #[test]
    fn test_filter_curl_exact_500_bytes() {
        let content = "a".repeat(500);
        let result = filter_curl_output(&content);
        assert!(result.content.contains("bytes total"));
    }

    #[test]
    fn test_is_html_detection() {
        assert!(is_html("<!DOCTYPE html><html><head></head></html>"));
        assert!(is_html("<html><body>Hello</body></html>"));
        assert!(is_html("<head><title>Test</title></head>"));
        assert!(is_html("<body>Content</body>"));
        assert!(!is_html("{\"json\": true}"));
        assert!(!is_html("plain text content"));
    }

    #[test]
    fn test_clean_html_removes_script_tags() {
        let html = r#"<html><head><script>alert('hello');</script></head><body>Content</body></html>"#;
        let cleaned = clean_html(html);
        assert!(!cleaned.contains("script"));
        assert!(!cleaned.contains("alert"));
        assert!(cleaned.contains("Content"));
    }

    #[test]
    fn test_clean_html_removes_style_tags() {
        let html = r#"<html><head><style>body { color: red; }</style></head><body>Content</body></html>"#;
        let cleaned = clean_html(html);
        assert!(!cleaned.contains("style"));
        assert!(!cleaned.contains("color: red"));
        assert!(cleaned.contains("Content"));
    }

    #[test]
    fn test_clean_html_removes_html_tags() {
        let html = r#"<html><body><p>Paragraph</p><div><span>Nested</span></div></body></html>"#;
        let cleaned = clean_html(html);
        assert!(!cleaned.contains("<p>"));
        assert!(!cleaned.contains("</p>"));
        assert!(!cleaned.contains("<div>"));
        assert!(cleaned.contains("Paragraph"));
        assert!(cleaned.contains("Nested"));
    }

    #[test]
    fn test_decode_html_entities() {
        assert_eq!(decode_html_entities("&amp;"), "&");
        assert_eq!(decode_html_entities("&lt;"), "<");
        assert_eq!(decode_html_entities("&gt;"), ">");
        assert_eq!(decode_html_entities("&quot;"), "\"");
        assert_eq!(decode_html_entities("&apos;"), "'");
        assert_eq!(decode_html_entities("&nbsp;"), " ");
        assert_eq!(decode_html_entities("&#39;"), "'");
        assert_eq!(decode_html_entities("&#x27;"), "'");
        assert_eq!(decode_html_entities("&copy;"), "©");
        assert_eq!(decode_html_entities("&trade;"), "™");
    }

    #[test]
    fn test_decode_html_entities_mixed() {
        let text = "Price: &pound;100 &amp; &euro;200";
        let decoded = decode_html_entities(text);
        assert!(decoded.contains("£"));
        assert!(decoded.contains("&"));
        assert!(decoded.contains("€"));
    }

    #[test]
    fn test_clean_html_full_example() {
        let html = r#"
<!DOCTYPE html>
<html>
<head>
    <title>Test Page</title>
    <script>
        console.log('This should be removed');
    </script>
    <style>
        body { background: white; }
    </style>
</head>
<body>
    <h1>Hello &amp; Welcome</h1>
    <p>This is a test paragraph with &lt;tags&gt;.</p>
</body>
</html>"#;
        let cleaned = clean_html(html);
        
        assert!(!cleaned.contains("script"));
        assert!(!cleaned.contains("style"));
        assert!(!cleaned.contains("<h1>"));
        assert!(!cleaned.contains("<p>"));
        assert!(cleaned.contains("Hello & Welcome"));
        assert!(cleaned.contains("This is a test paragraph"));
        assert!(cleaned.contains("with <tags>"));
    }

    #[test]
    fn test_filter_curl_html_output() {
        let html = r#"<html><head><script>alert('x')</script></head><body>Test &amp; Content</body></html>"#;
        let result = filter_curl_output(html);
        
        assert!(!result.content.contains("script"));
        assert!(!result.content.contains("alert"));
        assert!(!result.content.contains("<body>"));
        assert!(result.content.contains("Test & Content"));
    }

    #[test]
    fn test_unknown_entity_preserved() {
        assert_eq!(decode_html_entities("&unknownentity;"), "&unknownentity;");
    }

    #[test]
    fn test_entity_without_semicolon() {
        assert_eq!(decode_html_entities("&amp text"), "& text");
    }
}
