//! Offline checks for requested visuals. The PostgreSQL path is covered by
//! `pilot::visuals`, which runs with `make test-db`.
use super::*;
use crate::fixtures::FakeRenderer;
use std::sync::atomic::Ordering;

/// A multi-section Rulecheck-like diagram, as a model would write it.
pub(crate) const RULECHECK: &str = concat!(
    "<main style=\"padding:24px;background:#f7f5ff;font-family:system-ui\">",
    "<h1>Rulecheck pipeline</h1>",
    "<section style=\"border:1px solid #c9c2e8;border-radius:8px;padding:12px;margin:8px 0\">",
    "<h2>Load rules</h2><p>TypeScript rules compile to one reviewed bundle.</p></section>",
    "<section style=\"border:1px solid #c9c2e8;border-radius:8px;padding:12px;margin:8px 0\">",
    "<h2>Scan repository</h2><ul><li>Text and path rules</li><li>Config and import rules</li></ul></section>",
    "<section style=\"border:1px solid #c9c2e8;border-radius:8px;padding:12px;margin:8px 0\">",
    "<h2>Cross-file checks</h2><p>Join facts across files with <strong>fixtures</strong>.</p></section>",
    "<section style=\"border:1px solid #c9c2e8;border-radius:8px;padding:12px;margin:8px 0\">",
    "<h2>Report</h2><p>Same deterministic output locally and in CI.</p></section>",
    "</main>"
);

/// The tool arguments for a fragment alone, as a diagram is staged.
fn fragment(html: &str) -> crate::tools::Html {
    crate::tools::Html {
        html: html.into(),
        css: None,
        screen: None,
        alt: None,
    }
}

pub(crate) fn job(text: &str, mention: bool, ts: &str) -> Job {
    Job {
        mention,
        deadline: chrono::Utc::now() + chrono::Duration::seconds(90),
        watch_parent: None,
        proposal: None,
        edit_of: None,
        part_id: None,
        slack_parts: None,
        scheduled: false,
        mcp_ticket: None,
        choice_resume: None,
        paused: Default::default(),
        engaged: Default::default(),
        acted: Default::default(),
        claim_ms: 0,
        delay_ms: 0,
        claimed: None,
        audience: Default::default(),
        recalled: Default::default(),
        exchange: Default::default(),
        id: Uuid::new_v4(),
        token: Uuid::new_v4(),
        team_id: "T1".into(),
        generation: 1,
        channel: "C1".into(),
        root: "100.000001".into(),
        actor: "U1".into(),
        ts: ts.into(),
        text: text.into(),
        scope_revision: 1,
        model_revision: 1,
        model: "google/flash".into(),
        tools: true,
        org: String::new(),
        project: String::new(),
        project_id: String::new(),
        environment: String::new(),
        stage: crate::Stage::Read,
        answer: None,
        attempts: 1,
        grants: None,
    }
}

#[test]
fn rulecheck_diagram_is_a_valid_static_fragment_with_a_text_outline() {
    assert!(RULECHECK.len() <= 2400, "{}", RULECHECK.len());
    assert!(artifacts::valid(RULECHECK));
    let outline = artifacts::outline(RULECHECK);
    assert_eq!(outline.title, "Rulecheck pipeline");
    assert_eq!(
        outline.alt,
        "Rulecheck pipeline. 4 sections: Load rules, Scan repository, Cross-file checks, Report."
    );
    for text in [&outline.title, &outline.alt] {
        assert!(!text.contains(['<', '>']));
        assert!(!artifacts::has_markup(text));
    }
    let plain = artifacts::outline("<div><p>Checkout <strong>button</strong> states</p></div>");
    assert_eq!(plain.title, "Requested visual");
    assert_eq!(plain.alt, "Requested visual. Checkout button states");
}

#[test]
fn markup_is_detected_without_flagging_links_or_mentions() {
    assert!(artifacts::has_markup(RULECHECK));
    assert!(artifacts::has_markup("Here you go:\n<section style=\"x\">"));
    assert!(artifacts::has_markup("</div>"));
    assert!(artifacts::has_markup("<SCRIPT>"));
    for text in [
        "Rulecheck pipeline diagram.",
        "<@U1> see <https://example.org|docs>",
        "a < b and c > d",
        "Use `Vec<String>` here",
        "<!here>",
    ] {
        assert!(!artifacts::has_markup(text), "{text}");
    }
}

#[test]
fn only_an_explicit_request_addressed_to_hoot_can_render() {
    for text in [
        "Draw a diagram of the Rulecheck pipeline",
        "can you mock up the settings page?",
        "Make a mockup of checkout",
        "Please render a wireframe",
        "visualize the release flow",
    ] {
        assert!(requested(text), "{text}");
        assert!(directed(&job(text, true, "100.000001"), "mentions"));
    }
    for text in [
        "What changed in rulecheck?",
        "investigate checkout timeouts",
        "the drawer animation is broken",
        "renderer crashed again",
    ] {
        assert!(!requested(text), "{text}");
    }
    let ask = "Draw a diagram of the Rulecheck pipeline";
    // Ambient posts in Smart and All mode are never addressed to Hoot.
    for mode in ["smart", "all"] {
        assert!(!directed(&job(ask, false, "100.000002"), mode));
        assert!(!directed(&job(ask, false, "100.000001"), mode));
    }
    // A thread follow-up is part of Hoot's conversation in Threads mode.
    assert!(directed(&job(ask, false, "100.000002"), "threads"));
    assert!(!directed(&job(ask, false, "100.000001"), "threads"));
    let mut poll = job(ask, true, "watch:1");
    poll.watch_parent = Some(Uuid::new_v4());
    assert!(!directed(&poll, "threads"));
    // A Smart mode thread reply counts once the worker routed it to Hoot.
    let change = "Change the mockup header to blue";
    for mode in ["smart", "smart_sleeping"] {
        let reply = job(change, false, "100.000002");
        assert!(!directed(&reply, mode));
        reply
            .engaged
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(directed(&reply, mode));
        // The flag never makes an ambient post or another mode directed.
        let root = job(change, false, "100.000001");
        root.engaged
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(!directed(&root, mode));
        assert!(!directed(&reply, "all"));
        let mut poll = job(change, false, "100.000003");
        poll.watch_parent = Some(Uuid::new_v4());
        poll.engaged
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(!directed(&poll, mode));
        let chat = job("thanks, looks good", false, "100.000004");
        chat.engaged
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(!directed(&chat, mode));
    }
}

#[tokio::test]
async fn correction_stages_only_normalized_html() {
    let renderer = FakeRenderer::default();
    let notes = Mutex::new(Notes::default());
    let bad = stage_html(&notes, &fragment("<svg>private</svg>"));
    assert_eq!(bad["generated"], false);
    assert!(!bad["hint"].as_str().unwrap().contains("private"));
    assert!(notes.lock().unwrap().page.is_none());
    let good = stage_html(
        &notes,
        &fragment("<div class='box'>Input → Check<br/>Done</div>"),
    );
    assert_eq!(good["generated"], true);
    render_once(&renderer, &notes, true).await.unwrap();
    assert_eq!(renderer.calls.load(Ordering::Relaxed), 1);
    let n = notes.lock().unwrap();
    let html = &n.visual.as_ref().unwrap().page.html;
    assert_eq!(html, "<div class=\"box\">Input → Check<br>Done</div>");
    assert!(
        fallback(html, "Input is checked.", RENDER_FAILED)
            .contains("[Input]\n  ↓\n[Check]\n  ↓\n[Done]")
    );
}

#[tokio::test]
async fn renders_once_and_keeps_the_validated_png() {
    let renderer = FakeRenderer::default();
    let notes = Mutex::new(Notes::default());
    // Not requested: nothing renders, nothing is kept.
    assert_eq!(stage_html(&notes, &fragment(RULECHECK))["generated"], true);
    let denied = render_once(&renderer, &notes, false).await.unwrap();
    assert_eq!(denied["rendered"], false);
    assert_eq!(renderer.calls.load(Ordering::Relaxed), 0);
    assert!(notes.lock().unwrap().visual.is_none());

    let first = render_once(&renderer, &notes, true).await.unwrap();
    assert_eq!(first["rendered"], true);
    assert!(!first.to_string().contains("<h1>"));
    let again = render_once(&renderer, &notes, true).await.unwrap();
    assert_eq!(again["rendered"], true);
    assert_eq!(renderer.calls.load(Ordering::Relaxed), 1);
    let n = notes.lock().unwrap();
    let visual = n.visual.as_ref().unwrap();
    assert_eq!(visual.page.html, RULECHECK);
    assert_eq!(visual.page.preset, artifacts::Preset::Diagram);
    assert!(artifacts::png(&visual.png));
    assert_eq!(n.renders, 1);
}

fn page(html: &str, css: &str, screen: &str, alt: Option<&str>) -> crate::tools::Html {
    crate::tools::Html {
        html: html.into(),
        css: Some(css.into()),
        screen: Some(screen.into()),
        alt: alt.map(Into::into),
    }
}

#[tokio::test]
async fn a_page_gets_its_layout_facts_and_one_corrected_render() {
    let renderer = FakeRenderer::default();
    let notes = Mutex::new(Notes::default());
    // The browser will report a phone page 520 pixels wide and 1300 long.
    *renderer.measures.lock().unwrap() = Some((520, 1300));
    let first = page(
        "<main class='page'><h1>Checkout</h1><div class='row'>Total</div></main>",
        ".row { width: 520px }",
        "phone",
        Some("A checkout screen with the total."),
    );
    assert_eq!(stage_html(&notes, &first)["generated"], true);
    let result = render_once(&renderer, &notes, true).await.unwrap();
    assert_eq!(result["rendered"], true);
    assert_eq!(
        result["layout"],
        json!({"screen":"390x844","page_width":520,"page_height":1300,
            "overflows_sideways":true,"taller_than_screen":true,"cut_off_in_picture":false})
    );
    assert!(
        result["next"]
            .as_str()
            .unwrap()
            .contains("one corrected page")
    );
    // Numbers and fixed words only: nothing of the page comes back.
    assert!(!result.to_string().contains("Checkout") && !result.to_string().contains("row"));
    {
        let n = notes.lock().unwrap();
        let visual = n.visual.as_ref().unwrap();
        assert_eq!(visual.page.css, ".row{width:520px}");
        assert_eq!(visual.page.preset, artifacts::Preset::Phone);
        assert_eq!(
            visual.alt.as_deref(),
            Some("A checkout screen with the total.")
        );
    }
    // Asking again without a new page renders nothing.
    let again = render_once(&renderer, &notes, true).await.unwrap();
    assert_eq!(
        again["note"].as_str().unwrap().split('.').next(),
        Some("Already rendered")
    );
    assert_eq!(renderer.calls.load(Ordering::Relaxed), 1);

    // One corrected page replaces the first picture.
    *renderer.measures.lock().unwrap() = Some((390, 1300));
    let fixed = page(
        "<main class='page'><h1>Checkout</h1><div class='row'>Total due</div></main>",
        ".row{width:100%}",
        "phone",
        None,
    );
    let staged = stage_html(&notes, &fixed);
    assert_eq!(staged["generated"], true);
    assert!(
        staged["next"]
            .as_str()
            .unwrap()
            .contains("replaces the first picture")
    );
    let result = render_once(&renderer, &notes, true).await.unwrap();
    assert_eq!(result["rendered"], true);
    assert_eq!(result["layout"]["overflows_sideways"], false);
    assert!(result.get("next").is_none());
    assert_eq!(renderer.calls.load(Ordering::Relaxed), 2);
    {
        let n = notes.lock().unwrap();
        let visual = n.visual.as_ref().unwrap();
        assert!(visual.page.html.contains("Total due"));
        assert_eq!(visual.page.css, ".row{width:100%}");
        assert_eq!(visual.alt, None);
        assert_eq!(n.renders, MAX_RENDERS);
    }
    // Two renders are the limit: no third page, no third render.
    assert_eq!(
        stage_html(&notes, &fragment("<h1>Other</h1>"))["generated"],
        false
    );
    render_once(&renderer, &notes, true).await.unwrap();
    assert_eq!(renderer.calls.load(Ordering::Relaxed), 2);
    assert!(
        notes
            .lock()
            .unwrap()
            .visual
            .as_ref()
            .unwrap()
            .page
            .html
            .contains("Total due")
    );
}

#[tokio::test]
async fn the_first_picture_stands_when_its_correction_does_not_render() {
    let renderer = FakeRenderer::default();
    let notes = Mutex::new(Notes::default());
    stage_html(&notes, &fragment(RULECHECK));
    render_once(&renderer, &notes, true).await.unwrap();
    renderer.fail.store(true, Ordering::Relaxed);
    assert_eq!(
        stage_html(&notes, &fragment("<h1>Fixed</h1>"))["generated"],
        true
    );
    let result = render_once(&renderer, &notes, true).await.unwrap();
    assert_eq!(result["rendered"], false);
    assert!(result["reason"].as_str().unwrap().contains("first picture"));
    let n = notes.lock().unwrap();
    assert!(!n.render_failed);
    assert_eq!(n.visual.as_ref().unwrap().page.html, RULECHECK);
    assert_eq!(n.renders, MAX_RENDERS);
}

#[test]
fn a_page_outside_the_grammar_is_refused_with_a_fixed_hint() {
    let notes = Mutex::new(Notes::default());
    for (request, word) in [
        (
            page("<p>x</p>", ".a{background:url(private.png)}", "phone", None),
            "selectors",
        ),
        (
            page("<p>x</p>", &".a{color:red}".repeat(700), "phone", None),
            "8192",
        ),
        (page("<p>x</p>", "", "watch", None), "phone or desktop"),
        (
            page("<p>x</p>", "", "desktop", Some("See <b>private</b>")),
            "plain sentence",
        ),
        (
            page("<p>x</p>", "", "desktop", Some("at https://example.org")),
            "plain sentence",
        ),
        (page("<img>", "", "desktop", None), "listed static elements"),
    ] {
        let refused = stage_html(&notes, &request);
        assert_eq!(refused["generated"], false);
        let hint = refused["hint"].as_str().unwrap();
        assert!(hint.contains(word), "{hint}");
        assert!(!hint.contains("private"));
        assert!(!crate::tools::Action::Mockup(request).valid());
    }
    assert!(notes.lock().unwrap().page.is_none());
}

#[tokio::test]
async fn renderer_failure_and_pending_proposals_stop_safely() {
    let renderer = FakeRenderer::default();
    renderer.fail.store(true, Ordering::Relaxed);
    let notes = Mutex::new(Notes::default());
    stage_html(&notes, &fragment(RULECHECK));
    for _ in 0..2 {
        let result = render_once(&renderer, &notes, true).await.unwrap();
        assert_eq!(result["reason"], RENDER_FAILED);
    }
    assert_eq!(renderer.calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        stage_html(&notes, &fragment("<p>Replacement</p>"))["generated"],
        false
    );
    let text = fallback(RULECHECK, RULECHECK, RENDER_FAILED);
    assert!(!artifacts::has_markup(&text));
    assert!(text.contains("[Load rules]"));
    let mixed = fallback(
        RULECHECK,
        "Run `rulecheck` in CI.\n```html\n<main>private</main>\n```",
        RENDER_FAILED,
    );
    assert!(mixed.starts_with("Run `rulecheck` in CI."));
    assert!(!mixed.contains("private"));
    assert_eq!(mixed.matches("```").count(), 2);
    assert!(notes.lock().unwrap().render_failed);
    assert!(notes.lock().unwrap().visual.is_none());
    assert!(!RENDER_FAILED.contains('<'));

    // Without a fragment there is nothing to render.
    let empty = Mutex::new(Notes::default());
    assert!(render_once(&renderer, &empty, true).await.is_err());

    // An external write stays a proposal. The visual waits for a new message.
    let renderer = FakeRenderer::default();
    let drafted = Mutex::new(Notes::default());
    stage_html(&drafted, &fragment(RULECHECK));
    drafted.lock().unwrap().draft = Some((
        crate::tools::Action::Behavior(crate::tools::Mode {
            mode: "smart".into(),
            instructions: None,
            clear_instructions: None,
        }),
        json!({}),
    ));
    let held = render_once(&renderer, &drafted, true).await.unwrap();
    assert_eq!(held["rendered"], false);
    assert_eq!(renderer.calls.load(Ordering::Relaxed), 0);
}

#[test]
fn caption_is_one_short_plain_line() {
    assert_eq!(
        caption("Here is the Rulecheck pipeline.\n\nMore detail", "T"),
        "Here is the Rulecheck pipeline."
    );
    for unsafe_text in [
        "<main><h1>Rulecheck</h1></main>",
        "See https://example.org",
        &"long ".repeat(60),
        "",
    ] {
        assert_eq!(
            caption(unsafe_text, "Rulecheck pipeline"),
            "Rulecheck pipeline"
        );
    }
}

#[test]
fn sealed_fields_are_bound_to_the_row_field_and_key() {
    let config = crate::fixtures::config();
    let id = Uuid::new_v4();
    let sealed = seal(&config, id, "source", RULECHECK.as_bytes()).unwrap();
    assert!(!sealed.windows(9).any(|w| w == b"Rulecheck"));
    assert_eq!(
        open(&config, "key1", id, "source", &sealed).unwrap(),
        RULECHECK.as_bytes()
    );
    assert!(open(&config, "key1", id, "png", &sealed).is_err());
    assert!(open(&config, "key1", Uuid::new_v4(), "source", &sealed).is_err());
    assert!(open(&config, "key0", id, "source", &sealed).is_err());
    let mut tampered = sealed.clone();
    *tampered.last_mut().unwrap() ^= 1;
    assert!(open(&config, "key1", id, "source", &tampered).is_err());
    let mut other = crate::fixtures::config();
    other.generation = 2;
    assert!(open(&other, "key1", id, "source", &sealed).is_err());
    assert!(open(&config, "key1", id, "source", &sealed[..10]).is_err());
}

#[test]
fn handles_are_opaque_and_unique() {
    let a = handle();
    let b = handle();
    assert_ne!(a, b);
    assert!(valid_handle(&a) && valid_handle(&b));
    for bad in ["", "short", &format!("{a}x"), &a.replace(&a[..1], "/")] {
        assert!(!valid_handle(bad), "{bad}");
    }
}

pub(crate) fn payload(action: &str, handle: &str, user: &str, message: &str) -> Value {
    json!({
        "type":"block_actions","team":{"id":"T1"},"api_app_id":"A1","user":{"id":user},
        "trigger_id":"1337.4242.abcdef",
        "container":{"type":"message","is_ephemeral":false,"channel_id":"C1","message_ts":message,"thread_ts":"100.000001"},
        "actions":[{"type":"button","action_id":action,"block_id":BLOCK,"value":handle}]
    })
}

#[test]
fn clicks_accept_only_authenticated_visual_buttons() {
    let h = handle();
    let parsed = click(&payload(DOWNLOAD, &h, "U1", "200.000001"), "T1", "A1").unwrap();
    assert_eq!(
        parsed,
        Click {
            kind: Kind::Download,
            handle: h.clone(),
            actor: "U1".into(),
            channel: "C1".into(),
            message: "200.000001".into(),
            thread: Some("100.000001".into()),
            trigger: "1337.4242.abcdef".into(),
        }
    );
    assert_eq!(
        click(&payload(REGENERATE, &h, "U1", "200.000001"), "T1", "A1")
            .unwrap()
            .kind,
        Kind::Regenerate
    );
    assert!(click(&payload(DOWNLOAD, &h, "U1", "200.000001"), "T2", "A1").is_none());
    assert!(click(&payload(DOWNLOAD, &h, "U1", "200.000001"), "T1", "A2").is_none());
    let edits: [(&str, Value); 11] = [
        ("/actions/0/action_id", json!("hoot_confirm")),
        ("/actions/0/block_id", json!("proposal:1")),
        ("/actions/0/type", json!("static_select")),
        ("/actions/0/value", json!("<main>")),
        ("/container/is_ephemeral", json!(true)),
        ("/container/type", json!("view")),
        ("/container/channel_id", json!("D1")),
        ("/container/thread_ts", json!("not-a-ts")),
        ("/user/id", json!("B1")),
        ("/trigger_id", json!("../x")),
        ("/type", json!("view_submission")),
    ];
    for (pointer, value) in edits {
        let mut p = payload(DOWNLOAD, &h, "U1", "200.000001");
        *p.pointer_mut(pointer).unwrap() = value;
        assert!(click(&p, "T1", "A1").is_none(), "{pointer}");
    }
    let mut two = payload(DOWNLOAD, &h, "U1", "200.000001");
    let first = two["actions"][0].clone();
    two["actions"].as_array_mut().unwrap().push(first);
    assert!(click(&two, "T1", "A1").is_none());
}

fn target() -> Target {
    Target {
        id: Uuid::nil(),
        channel: "C1".into(),
        root: "100.000001".into(),
        actor: "U1".into(),
        version: 1,
        reply_ts: Some("200.000001".into()),
        live: true,
        superseded: false,
    }
}

#[test]
fn decisions_bind_buttons_to_requester_thread_grants_and_version() {
    let h = handle();
    let at = |kind: &str, user: &str, message: &str| {
        click(&payload(kind, &h, user, message), "T1", "A1").unwrap()
    };
    let download = at(DOWNLOAD, "U1", "200.000001");
    let regenerate = at(REGENERATE, "U1", "200.000001");
    let t = target();
    let Decision::Admit { key, root } = decide(&download, Some(&t)) else {
        panic!()
    };
    assert_eq!(root, "100.000001");
    // Slack redeliveries of one click share a key.
    assert_eq!(
        key,
        format!("button:download:{}:1337.4242.abcdef", Uuid::nil())
    );
    assert_eq!(decide(&download, Some(&t)), decide(&download, Some(&t)));
    let Decision::Admit { key, .. } = decide(&regenerate, Some(&t)) else {
        panic!()
    };
    assert_eq!(
        key,
        format!("button:regen:{}:1337.4242.abcdef", Uuid::nil())
    );
    // The key is opaque to Slack: neither the handle nor the run appears.
    assert!(!key.contains(&h));

    assert_eq!(decide(&download, None), Decision::Deny(STALE));
    let revoked = Target {
        live: false,
        ..target()
    };
    assert_eq!(decide(&download, Some(&revoked)), Decision::Deny(STALE));
    // A replay from another message, channel or thread.
    assert_eq!(
        decide(&at(DOWNLOAD, "U1", "200.000009"), Some(&t)),
        Decision::Deny(THREAD)
    );
    let mut elsewhere = download_in_thread(&h, "300.000001");
    assert_eq!(decide(&elsewhere, Some(&t)), Decision::Deny(THREAD));
    elsewhere.thread = None;
    assert!(matches!(
        decide(&elsewhere, Some(&t)),
        Decision::Admit { .. }
    ));
    let foreign = Target {
        channel: "C3".into(),
        ..target()
    };
    assert_eq!(decide(&download, Some(&foreign)), Decision::Deny(THREAD));
    let unsent = Target {
        reply_ts: None,
        ..target()
    };
    assert_eq!(decide(&download, Some(&unsent)), Decision::Deny(THREAD));
    // Only the requester can download or regenerate.
    for kind in [DOWNLOAD, REGENERATE] {
        assert_eq!(
            decide(&at(kind, "U2", "200.000001"), Some(&t)),
            Decision::Deny(REQUESTER)
        );
    }
    let newer = Target {
        superseded: true,
        ..target()
    };
    assert_eq!(
        decide(&regenerate, Some(&newer)),
        Decision::Deny(SUPERSEDED)
    );
    // Earlier versions stay downloadable.
    assert!(matches!(
        decide(&download, Some(&newer)),
        Decision::Admit { .. }
    ));
    let last = Target {
        version: MAX_VERSIONS,
        ..target()
    };
    assert_eq!(decide(&regenerate, Some(&last)), Decision::Deny(LIMIT));
    for text in [STALE, THREAD, REQUESTER, SUPERSEDED, LIMIT] {
        assert!(!text.contains(['<', '>']) && text.len() < 120);
    }
}

fn download_in_thread(h: &str, thread: &str) -> Click {
    let mut p = payload(DOWNLOAD, h, "U1", "200.000001");
    p["container"]["thread_ts"] = json!(thread);
    click(&p, "T1", "A1").unwrap()
}

#[test]
fn button_queue_keys_are_recognised_and_carry_the_parent() {
    let parent_id = Uuid::new_v4();
    let regen = job(
        "visual regenerate x",
        true,
        &format!("button:regen:{parent_id}:1.2.a"),
    );
    assert_eq!(parent(&regen), Some(parent_id));
    assert_eq!(parent(&job("draw", true, "100.000001")), None);
    assert_eq!(
        parent(&job("x", true, &format!("button:download:{parent_id}:7"))),
        None
    );
}
