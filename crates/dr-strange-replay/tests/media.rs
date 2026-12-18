//! Pictures, sound and video recorded through the live recorder in every wire
//! format: served back byte for byte, keyed by what they hold, and named but
//! never printed when a run is shown.

use dr_strange_core::Database;
use dr_strange_replay::canon::CallIds;
use dr_strange_replay::diverge::Quote;
use dr_strange_replay::fold::{RunsPlane, Source};
use dr_strange_replay::live::{Call, Format, Recorder, Served, append};
use dr_strange_replay::lookup::{Ask, Lookup, lookup};
use dr_strange_replay::noise::Noise;
use dr_strange_replay::rev::Stamper;
use dr_strange_replay::runs::{Listing, runs};
use dr_strange_replay::show::show;
use dr_strange_replay::sig::Signatures;
use serde_json::{Value, json};

const PLANE: &str = "media";

/// A screenshot's bytes, base64: long enough that printing them would show.
fn shot(seed: char) -> String {
    format!("iVBORw0KGgo{}", seed.to_string().repeat(400))
}

/// A data URL of `data` as a PNG.
fn url(data: &str) -> String {
    format!("data:image/png;base64,{data}")
}

/// A request in `format` that shows the model `data`, as the user's picture
/// and as a tool's screenshot where the format has tool results.
fn request(format: Format, data: &str) -> Value {
    let image = json!({"type": "image", "source":
        {"type": "base64", "media_type": "image/png", "data": data}});
    match format {
        Format::Anthropic => json!({"model": "m", "messages": [
            {"role": "user", "content": [{"type": "text", "text": "what is on screen?"}, image]},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "screenshot", "input": {}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": [image]}]}]}),
        Format::OpenAi => json!({"model": "m", "messages": [
            {"role": "user", "content": [{"type": "text", "text": "what is on screen?"},
                {"type": "image_url", "image_url": {"url": url(data)}}]},
            {"role": "assistant", "content": null, "tool_calls": [{"id": "t1", "type": "function",
                "function": {"name": "screenshot", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "t1", "content": [
                {"type": "image_url", "image_url": {"url": url(data)}}]}]}),
        Format::Responses => json!({"model": "m", "input": [
            {"role": "user", "content": [{"type": "input_text", "text": "what is on screen?"},
                {"type": "input_image", "image_url": url(data)}]},
            {"type": "function_call", "call_id": "t1", "name": "screenshot", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "t1", "output": [
                {"type": "input_image", "image_url": url(data)}]}]}),
        Format::Gemini => json!({"contents": [{"role": "user", "parts": [
            {"text": "what is in this clip?"},
            {"inlineData": {"mimeType": "video/mp4", "data": data}}]}]}),
    }
}

/// An answer in `format` that carries media of its own where the format can.
fn answer(format: Format) -> Value {
    match format {
        Format::Anthropic => json!({"id": "a", "model": "m", "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "a login form"}],
            "usage": {"input_tokens": 9, "output_tokens": 3}}),
        Format::OpenAi => json!({"model": "m", "choices": [{"finish_reason": "stop",
            "message": {"role": "assistant", "content": null,
                "audio": {"id": "au1", "data": shot('S'), "transcript": "a login form"}}}],
            "usage": {"prompt_tokens": 9, "completion_tokens": 3}}),
        Format::Responses => json!({"id": "r", "model": "m", "status": "completed", "output": [
            {"type": "image_generation_call", "id": "ig1", "status": "completed", "result": shot('R')},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "drawn"}]}],
            "usage": {"input_tokens": 9, "output_tokens": 3}}),
        Format::Gemini => json!({"modelVersion": "m", "candidates": [{"finishReason": "STOP",
            "content": {"role": "model", "parts": [{"inlineData": {"mimeType": "image/png", "data": shot('G')}}]}}],
            "usageMetadata": {"promptTokenCount": 9, "candidatesTokenCount": 3}}),
    }
}

const FORMATS: [Format; 4] = [
    Format::Anthropic,
    Format::OpenAi,
    Format::Responses,
    Format::Gemini,
];

/// Records `format`'s call showing `data` as the run `name`; returns the run's key.
fn record(db: &Database, format: Format, name: &str, data: &str) -> String {
    let mut ids = CallIds::default();
    let noise = Noise::none();
    let request = format
        .request(&request(format, data), &mut ids, &noise)
        .unwrap();
    let raw = answer(format);
    let response = format.response(&raw, &mut ids, &noise).unwrap();
    let plane = RunsPlane::of(PLANE);
    let rec = Recorder {
        plane: &plane,
        source: Source::PROXY,
        declared: Some(name),
        signatures: Signatures::none_ref(),
        rules: None,
        stamp: &Stamper::NONE,
    };
    let raw = raw.to_string();
    let call = Call {
        format,
        request: &request,
        response: &response,
        raw: Some(&raw),
        request_id: name,
        at: "2026-12-14T00:00:00Z",
        served: Served::Live,
        replayed_from: None,
        wire: Default::default(),
    };
    append(db, &rec, &call).unwrap().key
}

/// What a lookup of `format`'s call showing `data` finds.
fn find(db: &Database, format: Format, data: &str) -> Lookup {
    let request = format
        .request(
            &request(format, data),
            &mut CallIds::default(),
            &Noise::none(),
        )
        .unwrap();
    let plane = RunsPlane::of(PLANE);
    let ask = Ask {
        plane: &plane,
        format,
        pin: None,
        model: request.model.as_deref(),
        params: &[],
        claim: Default::default(),
    };
    lookup(db, &ask, &request).unwrap()
}

#[test]
fn an_answer_to_a_picture_is_served_whole_and_only_for_that_picture() {
    let db = Database::in_memory().unwrap();
    for format in FORMATS {
        record(&db, format, &format!("{format:?}"), &shot('A'));
        let Lookup::Hit(hit) = find(&db, format, &shot('A')) else {
            panic!("{format:?}: the recorded call is not served");
        };
        let served: Value = serde_json::from_str(&hit.raw).unwrap();
        assert_eq!(served, answer(format), "{format:?}: served as recorded");
        assert!(
            matches!(find(&db, format, &shot('B')), Lookup::Miss(_)),
            "{format:?}: another picture is another conversation"
        );
    }
}

#[test]
fn a_run_names_its_media_and_never_prints_the_bytes() {
    let db = Database::in_memory().unwrap();
    let keys: Vec<String> = FORMATS
        .iter()
        .map(|&f| record(&db, f, &format!("{f:?}"), &shot('A')))
        .collect();
    let plane = db.plane("media_runs").unwrap();
    let bytes = "AAAAAAAAAAAAAAAA";
    for key in &keys {
        let out = show(&plane, key, None).unwrap();
        assert!(!out.contains(bytes), "{out}");
        assert!(out.contains("sha:"), "{out}");
    }
    let anthropic = show(&plane, &keys[0], None).unwrap();
    assert!(
        anthropic.contains("\"what is on screen?\"\n[image/png 308 B sha:"),
        "{anthropic}"
    );
    assert!(
        anthropic.contains("← c0 ok: [image/png 308 B sha:"),
        "the screenshot the tool returned: {anthropic}"
    );
    let gemini = show(&plane, &keys[3], None).unwrap();
    assert!(gemini.contains("[video/mp4 308 B sha:"), "{gemini}");
    assert!(
        gemini.contains("[image/png 308 B sha:"),
        "the answer's picture: {gemini}"
    );
    let listed = runs(
        &plane,
        &Listing {
            withheld: true,
            ..Listing::default()
        },
    )
    .unwrap();
    assert!(!listed.contains(bytes), "{listed}");
    let quoted =
        dr_strange_replay::diverge::diverge(&plane, "what is on screen?", Quote::Withheld).unwrap();
    assert!(!quoted.contains(bytes), "{quoted}");
}
