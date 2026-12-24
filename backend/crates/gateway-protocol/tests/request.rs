//! 验证不同协议的共享请求事实

use gateway_protocol::request::request_facts;
use serde_json::json;

#[test]
fn string_digests_require_exact_bytes_even_after_chunk_splits_or_edits() {
    use gateway_protocol::request::JsonBodyBuffer;
    use sha2::{Digest, Sha256};

    let original = "大".repeat(12_000);
    let mut edited = original.clone();
    edited.replace_range(120..123, "中");
    let other = "y".repeat(16 * 1024);
    let json =
        serde_json::json!({"items":["short",original,other],"extra":"escaped\"value"}).to_string();
    for width in [1, 37, 8192, 16_384, 32_768, json.len()] {
        let mut body = JsonBodyBuffer::default();
        for chunk in json.as_bytes().chunks(width) {
            body.append(chunk, usize::MAX);
        }
        let (bytes, index) = body.finish();
        assert_eq!(bytes, json);
        let index = index.unwrap();
        for s in [&original, &other] {
            assert_eq!(
                index.lookup(s.as_bytes()),
                Some(Sha256::digest(s.as_bytes()).into())
            );
        }
        assert_eq!(index.lookup(edited.as_bytes()), None);
        assert_eq!(index.lookup(b"short"), None);
    }
}

#[test]
fn string_digests_index_only_unescaped_bytes_at_or_above_the_threshold() {
    use gateway_protocol::request::JsonBodyBuffer;
    use sha2::{Digest, Sha256};

    let below = "a".repeat(4095);
    let at = "b".repeat(4096);
    let above = "c".repeat(4097);
    let escaped = format!("{}\\\"{}", "d".repeat(2048), "e".repeat(2048));
    let json = serde_json::to_vec(&[&below, &at, &above, &escaped]).unwrap();
    let mut upload = JsonBodyBuffer::default();
    for byte in &json {
        upload.append(std::slice::from_ref(byte), json.len());
    }
    let (bytes, index) = upload.finish();
    assert_eq!(bytes.as_ref(), json.as_slice());
    let index = index.unwrap();
    assert_eq!(index.lookup(below.as_bytes()), None);
    assert_eq!(index.lookup(escaped.as_bytes()), None);
    for text in [&at, &above] {
        assert_eq!(
            index.lookup(text.as_bytes()),
            Some(Sha256::digest(text.as_bytes()).into())
        );
    }
}

#[test]
fn messages_facts_include_images_inside_tool_results() {
    let body = json!({"max_tokens":0,"messages":[{"role":"user","content":[{"type":"tool_result","content":[{"type":"image","source":{"type":"url","url":"https://example.com/image.png"}}]}]}],"tools":[{"name":"search"}],"thinking":{"type":"adaptive"},"output_config":{"format":{"type":"json_schema","schema":{"type":"object"}}}});
    let facts = request_facts("anthropic", body.as_object().expect("请求正文"));
    assert_eq!(facts.max_output_tokens, Some(0));
    assert!(facts.vision && facts.tools && facts.reasoning && facts.json_schema);
    assert!(!facts.native_continuation);
}

#[test]
fn responses_facts_keep_native_continuation_separate_from_history() {
    let body = json!({"max_output_tokens":123,"input":[],"previous_response_id":"resp_1"});
    let facts = request_facts("openai", body.as_object().expect("请求正文"));
    assert_eq!(facts.max_output_tokens, Some(123));
    assert!(facts.native_continuation);
    assert!(!facts.tools && !facts.vision && !facts.reasoning && !facts.json_schema);
}

#[test]
fn string_digests_skip_escaped_fragments_and_distinguish_equal_length_fields() {
    use gateway_protocol::request::JsonBodyBuffer;
    use sha2::{Digest, Sha256};

    let fragment = "a".repeat(8192);
    let suffix = "b".repeat(8192);
    let escaped = format!("{fragment}\n\\\"{suffix}");
    let fields = [
        format!("0{fragment}x"),
        format!("1{fragment}x"),
        format!("0{fragment}y"),
    ];
    let wire = serde_json::json!([escaped, fields]).to_string();
    for width in [1, 4096, 8195, wire.len()] {
        let mut body = JsonBodyBuffer::default();
        for chunk in wire.as_bytes().chunks(width) {
            body.append(chunk, usize::MAX);
        }
        let (bytes, index) = body.finish();
        assert_eq!(bytes, wire);
        let index = index.unwrap();
        for field in &fields {
            assert_eq!(
                index.lookup(field.as_bytes()),
                Some(Sha256::digest(field.as_bytes()).into())
            );
        }
        for skipped in [&escaped, &fragment, &suffix] {
            assert_eq!(index.lookup(skipped.as_bytes()), None);
        }
    }
}
