//! `core::task_detail` against a fake Asana serving the task fixtures.

use asn::api::attachments::{ATTACHMENT_FIELDS, Upload};
use asn::api::tasks::{STORY_FIELDS, TASK_FIELDS};
use asn::api::{ApiError, Client};
use asn::config::Token;
use asn::core;
use asn::core::mention;
use serde_json::{Value, json};
use wiremock::matchers::{
    body_string_contains, header_regex, method, path, query_param, query_param_is_missing,
};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TASK: &str = "1200000000000031";

fn fixture(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(format!("tests/fixtures/{name}")).unwrap())
        .unwrap()
}

fn client(server: &MockServer) -> Client {
    Client::new(&Token::new("test-token"), server.uri())
}

/// Serves the task, and (unless a test mounts its own) no attachments.
async fn serve_task(server: &MockServer, body: Value) {
    Mock::given(method("GET"))
        .and(path(format!("/tasks/{TASK}")))
        .and(query_param("opt_fields", TASK_FIELDS))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/attachments"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "data": [], "next_page": null })),
        )
        .with_priority(10)
        .mount(server)
        .await;
}

async fn serve_attachments(server: &MockServer, offset: Option<&str>, body: Value) {
    let mock = Mock::given(method("GET"))
        .and(path("/attachments"))
        .and(query_param("parent", TASK))
        .and(query_param("opt_fields", ATTACHMENT_FIELDS));
    let mock = match offset {
        Some(offset) => mock.and(query_param("offset", offset)),
        None => mock.and(query_param_is_missing("offset")),
    };
    mock.respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

async fn serve_stories(server: &MockServer, offset: Option<&str>, body: Value) {
    let mock = Mock::given(method("GET"))
        .and(path(format!("/tasks/{TASK}/stories")))
        .and(query_param("opt_fields", STORY_FIELDS));
    let mock = match offset {
        Some(offset) => mock.and(query_param("offset", offset)),
        None => mock.and(query_param_is_missing("offset")),
    };
    mock.respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn returns_the_task_with_its_fields() {
    let server = MockServer::start().await;
    serve_task(&server, fixture("task_full.json")).await;
    serve_stories(&server, None, fixture("stories_thread.json")).await;

    let detail = core::task_detail(&client(&server), TASK).await.unwrap();

    let expected = fixture("task_full.json");
    assert_eq!(detail.task.name, expected["data"]["name"]);
    assert_eq!(
        detail.task.due_on.as_deref(),
        expected["data"]["due_on"].as_str()
    );
    assert_eq!(detail.task.memberships.len(), 2);
    assert_eq!(detail.task.custom_fields[0].display_value, None);
}

#[tokio::test]
async fn keeps_only_comments_in_order_and_counts_the_activity() {
    let server = MockServer::start().await;
    serve_task(&server, fixture("task_full.json")).await;
    let stories = fixture("stories_thread.json");
    serve_stories(&server, None, stories.clone()).await;

    let detail = core::task_detail(&client(&server), TASK).await.unwrap();

    let all = stories["data"].as_array().unwrap();
    let comments: Vec<&str> = all
        .iter()
        .filter(|s| s["type"] == "comment")
        .map(|s| s["gid"].as_str().unwrap())
        .collect();
    let got: Vec<&str> = detail.comments.iter().map(|c| c.gid.as_str()).collect();
    assert_eq!(got, comments);
    assert_eq!(detail.comments.len(), 7);
    assert_eq!(detail.activity_count, all.len() - 7);
}

#[tokio::test]
async fn follows_story_pages_to_get_every_comment() {
    let server = MockServer::start().await;
    serve_task(&server, fixture("task_full.json")).await;
    let mut first = fixture("stories_thread.json");
    first["next_page"] = json!({ "offset": "s2", "path": "/x", "uri": "https://x" });
    serve_stories(&server, None, first).await;
    serve_stories(&server, Some("s2"), fixture("stories_thread.json")).await;

    let detail = core::task_detail(&client(&server), TASK).await.unwrap();

    assert_eq!(detail.comments.len(), 14);
}

#[tokio::test]
async fn completed_task_parses() {
    let server = MockServer::start().await;
    serve_task(&server, fixture("task_full_completed.json")).await;
    serve_stories(&server, None, json!({ "data": [], "next_page": null })).await;

    let detail = core::task_detail(&client(&server), TASK).await.unwrap();

    assert!(detail.task.completed);
    assert!(detail.comments.is_empty());
}

#[tokio::test]
async fn comment_posts_the_text_and_returns_the_new_story() {
    let server = MockServer::start().await;
    let stories = fixture("stories_thread.json");
    let created = stories["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["type"] == "comment")
        .unwrap()
        .clone();
    Mock::given(method("POST"))
        .and(path(format!("/tasks/{TASK}/stories")))
        .and(query_param("opt_fields", STORY_FIELDS))
        .and(wiremock::matchers::body_json(
            json!({ "data": { "text": "Ship it\n" } }),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "data": created })))
        .mount(&server)
        .await;

    let story = core::comment(&client(&server), TASK, "Ship it\n", &[])
        .await
        .unwrap();

    assert!(story.is_comment());
    assert_eq!(story.gid, created["gid"]);
}

// --- Description edits (T11) ----------------------------------------------

#[tokio::test]
async fn set_notes_writes_the_text_when_the_description_is_unchanged() {
    let server = MockServer::start().await;
    // Something else changed the task meanwhile (here, its modified_at): an
    // assignment, a comment, or Asana's own follow-up to a write. Only the
    // description matters (F29a).
    Mock::given(method("GET"))
        .and(path(format!("/tasks/{TASK}")))
        .and(query_param("opt_fields", "notes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": {
            "gid": TASK, "notes": "Old text\n", "modified_at": "2026-11-16T11:30:00.000Z"
        } })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("/tasks/{TASK}")))
        .and(wiremock::matchers::body_json(
            json!({ "data": { "notes": "New text" } }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": {} })))
        .expect(1)
        .mount(&server)
        .await;

    core::set_notes(
        &client(&server),
        TASK,
        "New text",
        &[],
        &[],
        Some("Old text"),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn set_notes_refuses_when_the_description_changed_meanwhile() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/tasks/{TASK}")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "data": { "gid": TASK, "notes": "Someone else's text" } })),
        )
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": {} })))
        .expect(0)
        .mount(&server)
        .await;

    let err = core::set_notes(
        &client(&server),
        TASK,
        "New text",
        &[],
        &[],
        Some("Old text"),
    )
    .await
    .unwrap_err();

    assert!(matches!(err, core::SaveNotesError::Conflict), "{err:?}");
    assert_eq!(
        err.to_string(),
        "the description was changed elsewhere while you were editing"
    );
}

#[test]
fn rich_text_is_detected_from_html_notes() {
    let plain = fixture("task_plain.json")["data"]["html_notes"]
        .as_str()
        .unwrap()
        .to_owned();
    let rich = fixture("task_rich.json")["data"]["html_notes"]
        .as_str()
        .unwrap()
        .to_owned();

    assert!(!core::has_formatting(&plain));
    assert!(core::has_formatting(&rich));
    assert!(core::has_formatting(
        "<body>see <a href=\"https://x\">this</a></body>"
    ));
    assert!(core::has_formatting("<body><ul><li>one</li></ul></body>"));
    assert!(core::has_formatting("<body><strong>bold</strong></body>"));
    // Mentions are kept when saving (F15), so they aren't formatting to lose.
    assert!(!core::has_formatting(
        "<body>hi <a data-asana-gid=\"1\" data-asana-type=\"user\">@Ada</a></body>"
    ));
    assert!(core::has_formatting(
        "<body><a data-asana-gid=\"1\">@Ada</a> see <a href=\"https://x\">this</a></body>"
    ));
    assert!(!core::has_formatting(
        "<body>Line one\nLine two &amp; more</body>"
    ));
    assert!(!core::has_formatting(""));
}

#[tokio::test]
async fn comment_reactions_are_parsed() {
    let server = MockServer::start().await;
    serve_task(&server, fixture("task_full.json")).await;
    let story = json!({
        "gid": "1", "type": "comment", "text": "hi",
        "created_at": "2026-11-03T09:11:43.087Z", "created_by": null,
        "reaction_summary": [
            { "emoji_base": "👍", "variant": "👍🏽", "count": 2, "reacted": true }
        ]
    });
    serve_stories(&server, None, json!({ "data": [story], "next_page": null })).await;

    let detail = core::task_detail(&client(&server), TASK).await.unwrap();

    let reactions = &detail.comments[0].reaction_summary;
    assert_eq!(reactions.len(), 1);
    assert_eq!(reactions[0].variant, "👍🏽");
    assert_eq!(reactions[0].count, 2);
}

#[test]
fn story_fields_request_reactions() {
    assert!(STORY_FIELDS.contains("reaction_summary.variant"));
    assert!(STORY_FIELDS.contains("reaction_summary.count"));
}

// --- Attachments ------------------------------------------------------------

#[tokio::test]
async fn task_detail_includes_the_attachments() {
    let server = MockServer::start().await;
    serve_task(&server, fixture("task_full.json")).await;
    serve_stories(&server, None, json!({ "data": [], "next_page": null })).await;
    serve_attachments(&server, None, fixture("attachments.json")).await;

    let detail = core::task_detail(&client(&server), TASK).await.unwrap();

    let names: Vec<&str> = detail.attachments.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["Checkout flow.png", "Spec.pdf", "Roadmap"]);
    assert_eq!(detail.attachments[0].size, Some(123_456));
    assert!(detail.attachments[0].download_url.is_some());
    assert_eq!(detail.attachments[2].resource_subtype, "gdrive");
    assert_eq!(detail.attachments[2].size, None);
}

#[tokio::test]
async fn task_detail_follows_attachment_pages() {
    let server = MockServer::start().await;
    serve_task(&server, fixture("task_full.json")).await;
    serve_stories(&server, None, json!({ "data": [], "next_page": null })).await;
    let mut first = fixture("attachments.json");
    first["next_page"] = json!({ "offset": "a2", "path": "/x", "uri": "https://x" });
    serve_attachments(&server, None, first).await;
    serve_attachments(&server, Some("a2"), fixture("attachments.json")).await;

    let detail = core::task_detail(&client(&server), TASK).await.unwrap();

    assert_eq!(detail.attachments.len(), 6);
}

#[tokio::test]
async fn download_fetches_the_file_without_the_asana_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/assets/shot.png"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1u8, 2, 3]))
        .mount(&server)
        .await;

    let bytes = asn::api::attachments::download(&format!("{}/assets/shot.png", server.uri()), 10)
        .await
        .unwrap();

    assert_eq!(bytes, [1, 2, 3]);
    let requests = server.received_requests().await.unwrap();
    assert!(requests[0].headers.get("authorization").is_none());
}

#[tokio::test]
async fn download_refuses_files_over_the_limit() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0u8; 2000]))
        .mount(&server)
        .await;

    let result = asn::api::attachments::download(&format!("{}/big.png", server.uri()), 1000).await;

    assert!(result.is_err());
}

#[tokio::test]
async fn download_reports_an_expired_link() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;

    let result = asn::api::attachments::download(&format!("{}/old.png", server.uri()), 1000).await;

    assert!(result.is_err());
}

#[tokio::test]
async fn a_task_whose_stories_asana_refuses_still_loads_without_comments() {
    let server = MockServer::start().await;
    serve_task(&server, fixture("task_full.json")).await;
    Mock::given(method("GET"))
        .and(path(format!("/tasks/{TASK}/stories")))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "errors": [{ "message": "The requested stories has the following unsupported parent in the public API: CommentStory" }]
        })))
        .mount(&server)
        .await;

    let detail = core::task_detail(&client(&server), TASK).await.unwrap();

    assert_eq!(detail.task.name, fixture("task_full.json")["data"]["name"]);
    assert!(detail.comments.is_empty());
    let error = detail.comments_error.unwrap();
    assert!(error.contains("unsupported parent"), "{error}");
}

#[tokio::test]
async fn a_failed_download_never_shows_the_signed_link() {
    let url = "http://127.0.0.1:1/assets/shot.png?X-Amz-Signature=secret";

    let err = asn::api::attachments::download(url, 1000)
        .await
        .unwrap_err();

    assert!(!err.to_string().contains("X-Amz-Signature"), "{err}");
}

// --- @-mentions (F15) -------------------------------------------------------

fn ada() -> core::mention::Mention {
    core::mention::Mention {
        label: "@Ada Lovelace".into(),
        gid: "1200000000000011".into(),
    }
}

#[tokio::test]
async fn a_comment_with_a_mention_is_posted_as_rich_text() {
    let server = MockServer::start().await;
    let created = fixture("stories_thread.json")["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["type"] == "comment")
        .unwrap()
        .clone();
    Mock::given(method("POST"))
        .and(path(format!("/tasks/{TASK}/stories")))
        .and(wiremock::matchers::body_json(json!({ "data": {
            "html_text": "<body>Thanks <a data-asana-gid=\"1200000000000011\"/> &amp; team</body>"
        } })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "data": created })))
        .expect(1)
        .mount(&server)
        .await;

    core::comment(
        &client(&server),
        TASK,
        "Thanks @Ada Lovelace & team",
        &[ada()],
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_description_with_a_mention_is_saved_as_rich_text() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path(format!("/tasks/{TASK}")))
        .and(wiremock::matchers::body_json(json!({ "data": {
            "html_notes": "<body>Owner: <a data-asana-gid=\"1200000000000011\"/></body>"
        } })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": {} })))
        .expect(1)
        .mount(&server)
        .await;

    core::set_notes(
        &client(&server),
        TASK,
        "Owner: @Ada Lovelace",
        &[ada()],
        &[],
        None,
    )
    .await
    .unwrap();
}

// --- Complete and assign (F16, F17) ----------------------------------------

#[tokio::test]
async fn completing_a_task_sets_completed() {
    let server = MockServer::start().await;
    for completed in [true, false] {
        Mock::given(method("PUT"))
            .and(path(format!("/tasks/{TASK}")))
            .and(wiremock::matchers::body_json(
                json!({ "data": { "completed": completed } }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": {} })))
            .expect(1)
            .mount(&server)
            .await;
    }

    core::set_completed(&client(&server), TASK, true)
        .await
        .unwrap();
    core::set_completed(&client(&server), TASK, false)
        .await
        .unwrap();
}

#[tokio::test]
async fn assigning_sends_the_assignee_and_returns_who_it_is_now() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path(format!("/tasks/{TASK}")))
        .and(query_param("opt_fields", "assignee.name"))
        .and(wiremock::matchers::body_json(
            json!({ "data": { "assignee": "me" } }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": {
            "gid": TASK,
            "assignee": { "gid": "1200000000000011", "name": "Ada Lovelace" }
        } })))
        .expect(1)
        .mount(&server)
        .await;

    let assignee = core::assign(&client(&server), TASK, Some("me"))
        .await
        .unwrap();

    assert_eq!(assignee.map(|a| a.name).as_deref(), Some("Ada Lovelace"));
}

#[tokio::test]
async fn unassigning_sends_null() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path(format!("/tasks/{TASK}")))
        .and(wiremock::matchers::body_json(
            json!({ "data": { "assignee": null } }),
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "data": { "gid": TASK, "assignee": null } })),
        )
        .expect(1)
        .mount(&server)
        .await;

    let assignee = core::assign(&client(&server), TASK, None).await.unwrap();

    assert_eq!(assignee, None);
}

/// Asana's answer to an upload: the new attachment.
fn uploaded(gid: &str, name: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "data": {
        "gid": gid,
        "name": name,
        "resource_subtype": "asana",
        "size": 14,
        "download_url": "https://files.example/shot.png",
    } }))
}

#[tokio::test]
async fn attach_uploads_the_file_to_the_task_and_returns_the_attachment() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .and(query_param("opt_fields", ATTACHMENT_FIELDS))
        .and(header_regex(
            "content-type",
            "^multipart/form-data; boundary=",
        ))
        .and(body_string_contains(format!(
            "name=\"parent\"\r\n\r\n{TASK}\r\n"
        )))
        .and(body_string_contains("name=\"file\"; filename=\"shot.png\""))
        .and(body_string_contains("image/png"))
        .and(body_string_contains("fake png bytes"))
        .respond_with(uploaded("1200000000000071", "shot.png"))
        .expect(1)
        .mount(&server)
        .await;
    let file = Upload::new("shot.png", b"fake png bytes".to_vec());

    let attachment = core::attach(&client(&server), TASK, &file).await.unwrap();

    assert_eq!(attachment.gid, "1200000000000071");
    assert_eq!(attachment.name, "shot.png");
}

#[tokio::test]
async fn attach_sends_the_file_again_after_a_rate_limit() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .respond_with(uploaded("1200000000000071", "shot.png"))
        .with_priority(2)
        .mount(&server)
        .await;
    let file = Upload::new("shot.png", b"fake png bytes".to_vec());

    let attachment = core::attach(&client(&server), TASK, &file).await.unwrap();

    assert_eq!(attachment.gid, "1200000000000071");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert!(String::from_utf8_lossy(&request.body).contains("fake png bytes"));
    }
}

#[tokio::test]
async fn a_refused_upload_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_json(json!({ "errors": [{ "message": "file: Missing input" }] })),
        )
        .mount(&server)
        .await;
    let file = Upload::new("shot.png", b"fake png bytes".to_vec());

    let result = core::attach(&client(&server), TASK, &file).await;

    assert!(
        matches!(&result, Err(ApiError::Status { status: 400, message }) if message == "file: Missing input"),
        "{result:?}"
    );
}

#[tokio::test]
async fn attach_all_stops_at_the_first_refusal_and_counts_what_was_attached() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .and(body_string_contains("filename=\"b.png\""))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_json(json!({ "errors": [{ "message": "file: too large" }] })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .respond_with(uploaded("1200000000000071", "a.png"))
        .with_priority(10)
        .mount(&server)
        .await;
    let files = [
        Upload::new("a.png", b"a".to_vec()),
        Upload::new("b.png", b"b".to_vec()),
        Upload::new("c.png", b"c".to_vec()),
    ];

    let result = core::attach_all(&client(&server), TASK, &files).await;

    let Err((attached, err)) = result else {
        panic!("{result:?}")
    };
    assert_eq!(attached, 1);
    assert!(err.to_string().contains("file: too large"), "{err}");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2, "c.png isn't sent after b.png's refusal");
}

#[tokio::test]
async fn attach_all_returns_every_attachment_in_order() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .and(body_string_contains("filename=\"b.png\""))
        .respond_with(uploaded("1200000000000072", "b.png"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .respond_with(uploaded("1200000000000071", "a.png"))
        .with_priority(10)
        .mount(&server)
        .await;
    let files = [
        Upload::new("a.png", b"a".to_vec()),
        Upload::new("b.png", b"b".to_vec()),
    ];

    let attached = core::attach_all(&client(&server), TASK, &files)
        .await
        .unwrap();

    let gids: Vec<&str> = attached.iter().map(|a| a.gid.as_str()).collect();
    assert_eq!(gids, ["1200000000000071", "1200000000000072"]);
}

/// The description is "Old text" on Asana.
async fn serve_notes(server: &MockServer, notes: &str) {
    Mock::given(method("GET"))
        .and(path(format!("/tasks/{TASK}")))
        .and(query_param("opt_fields", "notes"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "data": { "gid": TASK, "notes": notes } })),
        )
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_description_with_an_image_uploads_it_then_writes_it_inline() {
    let server = MockServer::start().await;
    serve_notes(&server, "Old text").await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .and(body_string_contains("filename=\"a.png\""))
        .respond_with(uploaded("1200000000000071", "a.png"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("/tasks/{TASK}")))
        .and(wiremock::matchers::body_json(json!({ "data": {
            "html_notes": "<body>New text\n<img data-asana-gid=\"1200000000000071\"/></body>"
        } })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": {} })))
        .expect(1)
        .mount(&server)
        .await;
    let a = mention::image(Upload::new("a.png", b"png".to_vec()), &[]);
    // Its label was deleted, so it isn't uploaded.
    let gone = mention::image(Upload::new("gone.png", b"png".to_vec()), &[]);

    core::set_notes(
        &client(&server),
        TASK,
        "New text\n[image: a.png]",
        &[],
        &[a, gone],
        Some("Old text"),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_description_changed_elsewhere_uploads_no_image() {
    let server = MockServer::start().await;
    serve_notes(&server, "Changed on the web").await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .respond_with(uploaded("1200000000000071", "a.png"))
        .expect(0)
        .mount(&server)
        .await;
    let a = mention::image(Upload::new("a.png", b"png".to_vec()), &[]);

    let result = core::set_notes(
        &client(&server),
        TASK,
        "New text\n[image: a.png]",
        &[],
        &[a],
        Some("Old text"),
    )
    .await;

    assert!(
        matches!(result, Err(core::SaveNotesError::Conflict)),
        "{result:?}"
    );
}

/// Asana's answer to a new comment: the first comment of the thread fixture.
fn comment_story() -> Value {
    fixture("stories_thread.json")["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["type"] == "comment")
        .unwrap()
        .clone()
}

#[tokio::test]
async fn a_comment_with_images_attaches_them_then_posts_the_text() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .respond_with(uploaded("1200000000000071", "a.png"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/tasks/{TASK}/stories")))
        .and(wiremock::matchers::body_json(
            json!({ "data": { "text": "Look" } }),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "data": comment_story() })))
        .expect(1)
        .mount(&server)
        .await;
    let images = [Upload::new("a.png", b"png".to_vec())];

    let story = core::comment_with_images(&client(&server), TASK, "Look", &[], &images)
        .await
        .unwrap();

    assert_eq!(story.unwrap().gid, comment_story()["gid"]);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests[0].url.path(), "/attachments", "images first");
}

#[tokio::test]
async fn only_images_post_no_comment() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .respond_with(uploaded("1200000000000071", "a.png"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/tasks/{TASK}/stories")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "data": comment_story() })))
        .expect(0)
        .mount(&server)
        .await;
    let images = [Upload::new("a.png", b"png".to_vec())];

    let story = core::comment_with_images(&client(&server), TASK, "", &[], &images)
        .await
        .unwrap();

    assert!(story.is_none());
}

#[tokio::test]
async fn a_refused_comment_after_its_images_counts_them_as_attached() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/attachments"))
        .respond_with(uploaded("1200000000000071", "a.png"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/tasks/{TASK}/stories")))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let images = [
        Upload::new("a.png", b"a".to_vec()),
        Upload::new("b.png", b"b".to_vec()),
    ];

    let result = core::comment_with_images(&client(&server), TASK, "Look", &[], &images).await;

    assert!(matches!(result, Err((2, _))), "{result:?}");
}
