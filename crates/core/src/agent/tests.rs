use super::*;

use tokio_util::sync::CancellationToken;

/// The title is the session's label everywhere the user looks: the list,
/// the header, the window title. One family emoji is 5 `chars` (three
/// faces and two ZWJ) but 1 grapheme, so the old char-based cap sliced a
/// face in half at the 60-unit mark.
#[test]
fn derive_title_cuts_on_a_grapheme_boundary() {
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    assert_eq!(family.chars().count(), 5, "3 faces + 2 ZWJ");
    let title = derive_title(&family.repeat(65));
    assert_eq!(title, format!("{}…", family.repeat(60)));
    // Cyrillic-sized text spelled with a combining mark stays in one piece
    assert_eq!(derive_title("e\u{0301}cole"), "e\u{0301}cole");
    assert_eq!(derive_title("   "), "New session");
}

/// The recorded bug (context budget): a session stored
/// `context_window = 0`
/// (a probe answered by a still-booting server), the threshold collapsed to
/// 0, so compaction fired on an empty chat, "exhausted" on the first
/// iteration and the full history was sent anyway - to be refused by the
/// server for being too long. Both symptoms, one cause.
#[test]
fn a_bogus_window_is_unknown_and_never_buys_a_zero_threshold() {
    let cfg = AgentConfig::default();
    assert_eq!(cfg.effective_window(Some(0)), 128_000);
    assert_eq!(cfg.effective_window(Some(4_095)), 128_000);
    assert_eq!(cfg.effective_window(None), 128_000);
    assert_eq!(cfg.effective_window(Some(262_144)), 262_144);

    // whatever the session claims, the budget it produces must be usable
    for claimed in [Some(0), Some(1), Some(4_095), Some(4_096), None] {
        let window = cfg.effective_window(claimed);
        assert!(
            cfg.compact_threshold(window) > 0,
            "window for {claimed:?} gave no room to work with"
        );
    }
    // even a directly handed absurd window keeps a positive trigger
    assert!(cfg.compact_threshold(1_024) > 0);
}

/// Real windows keep the documented reserve policy (window - the larger
/// of 15% and the 16k floor); the half-window cap must not change them.
#[test]
fn reserve_policy_for_real_windows_is_unchanged() {
    let cfg = AgentConfig::default();
    assert_eq!(cfg.compact_threshold(128_000), 128_000 - 19_200);
    assert_eq!(cfg.compact_threshold(262_144), 262_144 - 39_321);
    assert_eq!(cfg.compact_threshold(100_000), 100_000 - 16_384);
}

/// The harness used to stop a turn at 200 tool-loop iterations, which in the
/// field cut real work in half. The reference loop has no such cap (its
/// guards are per-phenomenon and reset on progress), so neither does this
/// one: a cap is opt-in, and the default must not be a number again.
#[test]
fn a_turn_has_no_iteration_cap_unless_somebody_asks() {
    assert_eq!(AgentConfig::default().max_turns, None);
    let capped = AgentConfig {
        max_turns: Some(3),
        ..Default::default()
    };
    assert_eq!(capped.max_turns, Some(3));
}

/// A row for the budget tests: content only, no session behind it.
fn row(role: Role, text: &str) -> Message {
    Message::note(Uuid::nil(), role, text)
}

/// The incident, as a test. On 2026-11-29 a turn ended in `400 request
/// exceeds the context window: prompt (262881 tokens) leaves no room to
/// answer in the context (262144)` while this harness's own budget still saw
/// headroom: the engine had been stating the real number on EVERY answer
/// (`usage.input_tokens`, stored on the row it describes) and nothing read
/// it. The estimate now stands on that number, so the fold fires where a byte
/// count alone still saw room.
#[test]
fn the_budget_stands_on_the_number_the_engine_reported() {
    let cfg = AgentConfig::default();
    let window = 262_144u64;
    let mut answered = row(Role::Assistant, "looking at the panel now");
    answered.usage = Some(Usage {
        input_tokens: 260_000,
        output_tokens: 1_533,
        cached_tokens: 250_000,
    });
    let context = vec![
        row(Role::System, "you are a coding agent"),
        row(Role::User, "fix the panel"),
        answered,
        row(Role::Tool, "a tool result the model has not been shown yet"),
    ];

    let naive = estimate_tokens(&context);
    let est = context_tokens(&context, 2_000);
    assert!(
        est.anchored,
        "an answer carrying a usage report anchors the budget"
    );
    assert_eq!(
        est.tokens,
        260_000 + 1_533 + estimate_tokens(&context[3..]),
        "the report covers everything through its own answer; only what came after it \
             is counted locally"
    );
    assert!(
        naive < cfg.compact_threshold(window),
        "the byte count alone saw room: {naive}"
    );
    assert!(
        est.tokens > cfg.compact_threshold(window),
        "the engine's own number does not: {}",
        est.tokens
    );
}

/// A fold's summary row reports the summarization prompt, not this
/// conversation, and the history that report counted no longer exists: it
/// anchors nothing. With no anchor left the number is the local sum plus the
/// tool schemas, which nothing has billed yet in that shape.
#[test]
fn a_folds_summary_row_anchors_nothing() {
    let mut old = row(Role::Assistant, "an answer from before the fold");
    old.usage = Some(Usage {
        input_tokens: 90_000,
        output_tokens: 200,
        cached_tokens: 0,
    });
    let mut summary = row(Role::User, "summary of the earlier turns");
    summary.is_compaction = true;
    summary.usage = Some(Usage {
        input_tokens: 95_000,
        output_tokens: 400,
        cached_tokens: 0,
    });
    let context = vec![
        row(Role::System, "sys"),
        old,
        summary,
        row(Role::User, "a new ask"),
    ];

    let est = context_tokens(&context, 3_000);
    assert!(
        !est.anchored,
        "the marker invalidates every report at or before it"
    );
    assert_eq!(
        est.tokens,
        estimate_tokens(&context) + 3_000,
        "unanchored: sum plus schemas"
    );
}

/// The half of the same rule a person actually saw. A fold keeps a recent
/// tail of the old history INSIDE the window, so the rows after the marker
/// include pre-fold answers whose `usage_in` counted the whole pre-fold
/// prompt — and right after a fold there is nothing else to anchor on. This
/// session, folded 2026-11-30 20:41, came back from a restart reading 215 858
/// of a 262 144 window (82%, yellow, next to a `compact` that answered
/// "nothing to fold") while its next answer cost 59 766 tokens.
#[test]
fn what_a_fold_kept_anchors_nothing_either() {
    let mut kept = row(Role::Assistant, "an answer the fold kept in the window");
    kept.seq = 9_129;
    kept.usage = Some(Usage {
        input_tokens: 214_000,
        output_tokens: 1_858,
        cached_tokens: 0,
    });
    let mut summary = row(Role::User, "summary of the earlier turns");
    summary.is_compaction = true;
    summary.seq = 9_131;
    summary.first_kept_seq = Some(9_083);
    // [system, summary, kept…] — the order `compact::fold_window` returns.
    let window = vec![
        row(Role::System, "sys"),
        summary,
        kept,
        row(Role::Tool, "a tool result"),
    ];

    let est = context_tokens(&window, 3_000);
    assert!(
        !est.anchored,
        "a kept row's report describes a prompt the fold replaced"
    );
    assert_eq!(
        est.tokens,
        estimate_tokens(&window) + 3_000,
        "so the window is measured locally, plus what no engine has billed"
    );
    assert!(
        est.tokens < 215_858,
        "and that number is nothing like the one the stale report gave: {}",
        est.tokens
    );

    // One answer SENT after the fold anchors the budget again, on its own size.
    let mut fresh = row(Role::Assistant, "the first answer after the fold");
    fresh.seq = 9_132;
    fresh.usage = Some(Usage {
        input_tokens: 18_000,
        output_tokens: 300,
        cached_tokens: 0,
    });
    let mut window = window;
    window.push(fresh);
    let est = context_tokens(&window, 3_000);
    assert!(
        est.anchored,
        "a report made after the fold describes this window"
    );
    assert_eq!(
        est.tokens, 18_300,
        "and it covers everything through its own answer"
    );
}

/// Cyrillic is two UTF-8 bytes per char and tokenizes near one token per
/// char, so a char-based count halves a Russian history (and by three for
/// CJK). Bytes are the unit for that reason — and `str::len()` already is.
#[test]
fn a_cyrillic_history_is_counted_in_bytes_not_chars() {
    let russian = "привет мир ".repeat(500);
    assert_eq!((russian.chars().count(), russian.len()), (5_500, 10_000));
    let est = estimate_tokens(&[row(Role::User, &russian)]);
    assert!(
        est > 4_000,
        "10 KB at 2.5 bytes/token is ~4k tokens, got {est}"
    );
    // The old `chars/4` called this same row 1 375 tokens — a third of what
    // the engine charges for it.
    assert!(
        est > 2 * (russian.chars().count() as u64 / 4),
        "the byte rate must not collapse to the char rate: {est}"
    );
}

/// The tool schemas ride on every request and the engine charges them; they
/// are not messages, so until something answers nothing else counts them.
#[test]
fn tool_schemas_are_part_of_the_cost_until_the_engine_answers() {
    let specs = vec![crate::provider::ToolSpec {
        name: "bash".into(),
        description: "Run one shell command line and return its output".into(),
        parameters: serde_json::json!({"type":"object","properties":{"command":{"type":"string"}}}),
    }];
    let t = schema_tokens(&specs);
    assert!(
        t > 0 && t < 200,
        "a ~150-byte schema is tens of tokens, got {t}"
    );
}

/// Photographic statistics at `w`x`h`: entropy the PNG encoder cannot beat,
/// which is what a pasted photograph is (a clipboard PNG always arrives RGBA).
fn noisy_png(w: u32, h: u32) -> Vec<u8> {
    let mut img = image::RgbImage::new(w, h);
    let mut s = 0x2545F491u32;
    for px in img.pixels_mut() {
        s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let v = (s >> 16) as u8;
        *px = image::Rgb([v, v.rotate_left(2), v.rotate_right(3)]);
    }
    let mut out = Vec::new();
    image::ImageEncoder::write_image(
        image::codecs::png::PngEncoder::new(&mut out),
        img.as_raw(),
        img.width(),
        img.height(),
        image::ExtendedColorType::Rgb8,
    )
    .expect("png");
    out
}

/// A picture costs the pixels a vision encoder slices, not the bytes that carry
/// them. Measured in the author's session on 2026-12-04: a pasted 554x483 photo
/// filled the header bar from ~25k to ~180k tokens, and the provider's own
/// usage report for that turn said the real number was ~40k, so the bar fell
/// back the moment the answer started arriving. Folding decisions and the
/// pre-send floor read the same estimate, so both acted on that 400x error.
#[test]
fn a_picture_costs_its_pixels_not_its_bytes() {
    use base64::Engine as _;
    let png = noisy_png(554, 483);
    assert!(
        png.len() > 300_000,
        "the fixture must be a heavy file: {}",
        png.len()
    );
    let mut m = row(Role::User, "what is on this?");
    m.blocks.push(ContentBlock::Image {
        media_type: "image/png".into(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(&png),
        note: None,
    });

    // ceil(554/28) x ceil(483/28) = 20 x 18 = 360 patches, plus the row's words.
    let est = estimate_tokens(&[m]);
    assert!(
        (360..600).contains(&est),
        "360 vision tokens plus a sentence, got {est}"
    );
    assert!(
        est * 200 < png.len() as u64,
        "the byte rate priced this picture hundreds of times over what the reader charges: {est}"
    );
}

/// A block that claims to be a picture but names no readable size is charged
/// the largest bill one picture can carry: bounded, so an undecodable blob can
/// neither fill the window on its own nor pass for free.
#[test]
fn an_unmeasurable_picture_is_charged_the_worst_case_once() {
    use base64::Engine as _;
    let mut m = row(Role::User, "");
    m.blocks.push(ContentBlock::Image {
        media_type: "image/png".into(),
        data_base64: base64::engine::general_purpose::STANDARD
            .encode("no header here".repeat(2000)),
        note: None,
    });
    assert_eq!(
        estimate_tokens(&[m]),
        IMAGE_MAX_TOKENS + 4,
        "the same price however many kilobytes the blob holds"
    );
}

/// A picture and a sentence in one row are counted separately: the words at the
/// byte rate, the pixels as patches, never the base64 as words.
#[test]
fn a_rows_words_and_picture_are_priced_apart() {
    use base64::Engine as _;
    let png = noisy_png(280, 280);
    let text = "x".repeat(2_500);
    let mut m = row(Role::User, &text);
    m.blocks.push(ContentBlock::Image {
        media_type: "image/png".into(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(&png),
        note: None,
    });
    // 2500 bytes at 2.5/token + 4, and ceil(280/28)^2 = 100 patches.
    assert_eq!(estimate_tokens(&[m]), 2_500 * 2 / 5 + 4 + 100);
}

// ---------------------------------------------------------------------------
// PauseGate: the hold a paused turn parks on (see `AgentEvent::PauseChanged`).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_open_gate_parks_at_once() {
    let gate = PauseGate::new();
    let cancel = CancellationToken::new();
    // Not held: park returns true immediately — the common case, every
    // boundary of an unpaused turn pays nothing for the feature.
    assert!(gate.park(&cancel).await);
    assert!(!gate.is_paused());
}

#[tokio::test]
async fn a_held_gate_parks_until_resumed() {
    let gate = PauseGate::new();
    let cancel = CancellationToken::new();
    gate.pause();
    assert!(gate.is_paused());

    let g = gate.clone();
    let parked = tokio::spawn(async move { g.park(&cancel).await });
    // Let the parked task actually reach the wait before judging it.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        !parked.is_finished(),
        "a held gate must park, not return — that is the whole feature"
    );

    gate.resume();
    assert!(!gate.is_paused());
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), parked)
        .await
        .expect("resume must release the park")
        .unwrap();
    assert!(outcome, "a released park returns true: the turn carries on");
}

#[tokio::test]
async fn a_cancel_releases_a_park_even_while_held() {
    let gate = PauseGate::new();
    let cancel = CancellationToken::new();
    gate.pause();
    let c = cancel.clone();
    let parked = tokio::spawn(async move { gate.park(&c).await });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    cancel.cancel();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), parked)
        .await
        .expect("cancel must release a held park")
        .unwrap();
    assert!(
        !outcome,
        "a cancelled park returns false, so the turn takes its unwind path"
    );
}
