//! Synthetic fixture receipts must never persist a model's private channel.
use serde_json::Value;
use std::io::{self, Read, Write};
use std::path::Path;

pub fn is_pipe(path: &Path) -> bool { path.as_os_str() == "-" }

pub fn read_fixture(path: &Path, stdin: &mut impl Read, file: impl FnOnce(&Path) -> io::Result<Vec<u8>>) -> io::Result<Vec<u8>> {
    if is_pipe(path) {
        let mut bytes = Vec::new();
        stdin.read_to_end(&mut bytes)?;
        Ok(bytes)
    } else {
        file(path)
    }
}

pub fn save_report(path: &Path, report: &Value, stdout: &mut impl Write, file: impl FnOnce(&Path, &[u8]) -> io::Result<()>) -> io::Result<()> {
    if is_pipe(path) {
        let mut bytes = serde_json::to_vec(report).map_err(io::Error::other)?;
        bytes.push(b'\n');
        stdout.write_all(&bytes)?;
        stdout.flush()
    } else {
        file(path, &serde_json::to_vec_pretty(report).map_err(io::Error::other)?)
    }
}

pub fn fixture_error(error: &serde_json::Error, piped: bool) -> String {
    if piped { format!("invalid piped fixture JSON at line {} column {}", error.line(), error.column()) }
    else { error.to_string() }
}

pub fn protect(status: &'static str, text: String, error: Option<String>, words: Vec<Value>) -> (&'static str, String, Option<String>, Vec<Value>) {
    // Token events may split a delimiter, and a timeout/error may have no terminal text. Nothing is serialized
    // until this check; both views of the generated output must be discarded on a private-channel marker.
    let stream: String = words.iter().filter_map(|v| v.get("token").and_then(Value::as_str).or_else(|| v.get("text").and_then(Value::as_str))).collect();
    if private_channel(&text) || private_channel(&stream) || error.as_deref().is_some_and(private_channel) {
        ("error", String::new(), Some("Unexpected private model channel; output was not recorded".into()), Vec::new())
    } else {
        (status, text, error, words)
    }
}

fn private_channel(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("<|channel>") || lower.contains("<channel|>") { return true; }
    ["<think", "</think", "<analysis", "</analysis", "<reasoning", "</reasoning"].iter().any(|tag| {
        lower.match_indices(tag).any(|(i, _)| lower[i + tag.len()..].chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn pipe_input_and_jsonl_output_never_call_filesystem_hooks() {
        let bytes = b"{\"synthetic\":true,\"cases\":[]}";
        let read = read_fixture(Path::new("-"), &mut &bytes[..], |_| panic!("pipe input reached filesystem")).unwrap();
        assert_eq!(read, bytes);
        let value = json!({"fixture":"PIPE_TEST_SENTINEL\nsecond line"});
        let mut output = Vec::new();
        for _ in 0..2 { save_report(Path::new("-"), &value, &mut output, |_, _| panic!("pipe output reached filesystem")).unwrap(); }
        let text = String::from_utf8(output).unwrap();
        let lines: Vec<_> = text.lines().collect(); assert_eq!(lines.len(), 2);
        for line in lines { assert_eq!(serde_json::from_str::<Value>(line).unwrap(), value); }
        assert!(text.ends_with('\n'));
    }
    #[test]
    fn normal_file_report_keeps_its_pretty_bytes_and_does_not_write_stdout() {
        let value=json!({"synthetic":true}); let mut stdout=Vec::new(); let mut stored=Vec::new();
        save_report(Path::new("fixture.json"), &value, &mut stdout, |path, data| { assert_eq!(path,Path::new("fixture.json"));stored.extend_from_slice(data);Ok(()) }).unwrap();
        assert!(stdout.is_empty()); assert_eq!(stored,serde_json::to_vec_pretty(&value).unwrap());
    }
    #[test]
    fn piped_parse_error_cannot_echo_input_values() {
        let error=serde_json::from_str::<u32>("\"PIPE_TEST_SENTINEL\"").unwrap_err();
        assert!(error.to_string().contains("PIPE_TEST_SENTINEL"));
        assert!(!fixture_error(&error,true).contains("PIPE_TEST_SENTINEL"));
        assert_eq!(fixture_error(&error,false),error.to_string());
    }
    #[test]
    fn ordinary_final_capture_is_unchanged() {
        let words = vec![json!({"token":"Hello"})];
        assert_eq!(protect("done", "Hello".into(), None, words.clone()), ("done", "Hello".into(), None, words));
    }
    #[test]
    fn private_terminal_text_is_discarded_before_serialization() {
        let capture = protect("done", "<think>CAPTURE_TEST_SENTINEL</think>Final".into(), None, vec![]);
        assert_eq!(capture.0, "error"); assert!(capture.1.is_empty()); assert!(capture.3.is_empty());
        assert!(!serde_json::to_string(&capture).unwrap().contains("CAPTURE_TEST_SENTINEL"));
    }
    #[test]
    fn split_channel_in_partial_stream_is_discarded_on_timeout() {
        let capture = protect("timeout", String::new(), None, vec![json!({"token":"<th"}),json!({"token":"ink>CAPTURE_TEST_SENTINEL"})]);
        assert_eq!(capture.0,"error"); assert!(capture.3.is_empty());
        assert!(!serde_json::to_string(&capture).unwrap().contains("CAPTURE_TEST_SENTINEL"));
    }
    #[test]
    fn other_private_channel_and_error_fields_are_not_preserved() {
        let capture = protect("error", String::new(), Some("<|channel>thought CAPTURE_TEST_SENTINEL".into()),vec![]);
        assert_eq!(capture.0,"error"); assert!(!serde_json::to_string(&capture).unwrap().contains("CAPTURE_TEST_SENTINEL"));
    }
    #[test]
    fn similar_literal_identifier_is_not_a_private_tag() {
        let value="<thinker> is an identifier; thinking is a word.";
        assert_eq!(protect("done",value.into(),None,vec![]).1,value);
    }
}
