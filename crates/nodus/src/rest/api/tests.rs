use core::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use serde_json::Value;

use crate::actions::{
    AccountActions, AdminActions, Browse, FilterActions, FilterV1Actions, HighlightActions,
    InstanceMeta, MarkerActions, MediaActions, MigrationActions, ScheduleActions, SessionActions,
    SettingsActions, StatusActions, TagActions,
};
use crate::api::InstanceApi;
use crate::model::{
    Attendance, Draft, EventDraft, FilterAction, FilterContext, FilterDraft, FilterV1Draft,
    LocalId, MarkerTimeline, MarkerUpdate, MigrationRefusal, Place, PollDraft, PreferenceRefusal,
    Preferences, PreferencesPatch, ProfileField, ProfileImage, ProfileUpdate, Visibility,
};
use crate::rest::{HttpRequest, HttpResponse, RestInstance, Transport};
use crate::{Error, Instance, Result};

#[derive(Clone)]
struct RecordedRequest {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

impl RecordedRequest {
    fn form_pairs(&self) -> Vec<(String, String)> {
        let bytes = self.body.as_deref().unwrap_or_default();
        url::form_urlencoded::parse(bytes)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Default)]
struct MockTransport {
    requests: Rc<RefCell<Vec<RecordedRequest>>>,
    responses: Rc<RefCell<VecDeque<HttpResponse>>>,
}

impl MockTransport {
    fn with_responses(responses: Vec<HttpResponse>) -> Self {
        Self {
            requests: Rc::default(),
            responses: Rc::new(RefCell::new(responses.into())),
        }
    }
}

impl Transport for MockTransport {
    fn send(
        &self,
        request: HttpRequest,
    ) -> impl core::future::Future<Output = Result<HttpResponse>> {
        self.requests.borrow_mut().push(RecordedRequest {
            method: request.method.as_str().to_owned(),
            url: request.url.to_string(),
            headers: request.headers,
            body: request.body,
        });
        let response = self
            .responses
            .borrow_mut()
            .pop_front()
            .unwrap_or(HttpResponse {
                status: 200,
                retry_after_s: None,
                link: None,
                backfill_pending: false,
                body: b"{}".to_vec(),
            });
        core::future::ready(Ok(response))
    }
}

fn instance_with(
    responses: Vec<HttpResponse>,
) -> (
    RestInstance<MockTransport>,
    Rc<RefCell<Vec<RecordedRequest>>>,
) {
    let transport = MockTransport::with_responses(responses);
    let requests = Rc::clone(&transport.requests);
    let instance = Instance::parse("https://mastodon.example").expect("valid host");
    (
        RestInstance::with_transport(&instance, "token", transport),
        requests,
    )
}

fn ok_json(json: &str) -> HttpResponse {
    HttpResponse {
        status: 200,
        retry_after_s: None,
        link: None,
        backfill_pending: false,
        body: json.as_bytes().to_vec(),
    }
}

fn ok_empty(status: u16) -> HttpResponse {
    HttpResponse {
        status,
        retry_after_s: None,
        link: None,
        backfill_pending: false,
        body: Vec::new(),
    }
}

fn block_on<F: core::future::Future>(future: F) -> F::Output {
    let mut future = core::pin::pin!(future);
    let mut context = core::task::Context::from_waker(core::task::Waker::noop());
    match future.as_mut().poll(&mut context) {
        core::task::Poll::Ready(output) => output,
        core::task::Poll::Pending => panic!("the mock transport never pends"),
    }
}

const MINIMAL_STATUS_JSON: &str = r#"{"id":"1","created_at":"2026-01-01T00:00:00Z","content":"","visibility":"public","account":{"id":"1","acct":"alice","display_name":"Alice"}}"#;
const MINIMAL_ACCOUNT_JSON: &str = r#"{"id":"1","acct":"alice","display_name":"Alice"}"#;
const MINIMAL_FILTER_JSON: &str =
    r#"{"id":"1","title":"Spoilers","context":["home"],"filter_action":"warn","keywords":[]}"#;
const MINIMAL_FILTER_V1_JSON: &str =
    r#"{"id":"1","phrase":"spoiler","context":["home"],"irreversible":true}"#;
const MINIMAL_SCHEDULED_JSON: &str =
    r#"{"id":"1","scheduled_at":"2026-12-01T12:00:00Z","params":{"text":"hello"}}"#;

#[test]
fn vote_decodes_poll_directly_from_votes_endpoint() {
    let poll_json = r#"{
        "id": "42",
        "expires_at": null,
        "expired": false,
        "multiple": true,
        "votes_count": 3,
        "voters_count": 2,
        "voted": true,
        "own_votes": [0, 2],
        "options": [
            {"title": "a", "votes_count": 2},
            {"title": "b", "votes_count": 1}
        ],
        "emojis": []
    }"#;
    let (instance, requests) = instance_with(vec![ok_json(poll_json)]);

    let poll: crate::model::Poll = block_on(instance.vote("42", &[0, 2]))
        .expect("vote should decode Poll from POST /api/v1/polls/42/votes");
    assert_eq!(poll.id, "42");
    assert!(poll.voted);
    assert_eq!(poll.own_votes, vec![0, 2]);
    assert_eq!(poll.votes_count, 3);

    let recorded = requests.borrow();
    assert_eq!(recorded.len(), 1, "vote should only issue one POST request");
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(
        recorded[0].url,
        "https://mastodon.example/api/v1/polls/42/votes"
    );
    assert_eq!(
        recorded[0].form_pairs(),
        vec![
            ("choices[]".to_owned(), "0".to_owned()),
            ("choices[]".to_owned(), "2".to_owned()),
        ]
    );
}

#[test]
fn unit_endpoints_succeed_on_empty_bodies_and_json_objects() {
    for response in [
        ok_empty(200),
        ok_empty(204),
        ok_json("{}"),
        ok_json(r#"{"id":"9","following":false}"#),
    ] {
        let (instance, _) = instance_with(vec![
            response.clone(),
            response.clone(),
            response.clone(),
            response.clone(),
            response.clone(),
            response.clone(),
            response.clone(),
            response.clone(),
            response.clone(),
            response.clone(),
            response.clone(),
            response,
        ]);

        let id = LocalId("9".to_owned());
        block_on(instance.reject_follow_request(&id)).expect("reject_follow_request");
        block_on(instance.delete_domain_allow("9")).expect("delete_domain_allow");
        block_on(instance.delete_domain_block("9")).expect("delete_domain_block");
        block_on(instance.delete_filter("9")).expect("delete_filter");
        block_on(instance.unfeature_tag("9")).expect("unfeature_tag");
        block_on(instance.cancel_scheduled("9")).expect("cancel_scheduled");
        block_on(instance.dismiss_announcement("9")).expect("dismiss_announcement");
        block_on(instance.delete_status("9")).expect("delete_status");
        block_on(instance.delete_list("9")).expect("delete_list");
        block_on(instance.add_to_list("9", std::slice::from_ref(&id))).expect("add_to_list");
        block_on(instance.remove_from_list("9", std::slice::from_ref(&id)))
            .expect("remove_from_list");
        block_on(instance.mark_conversation_read("9")).expect("mark_conversation_read");
    }
}

#[test]
fn unit_endpoints_map_non_2xx_statuses_to_errors() {
    let (instance, _) = instance_with(vec![
        HttpResponse {
            status: 401,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: Vec::new(),
        },
        HttpResponse {
            status: 429,
            retry_after_s: Some(60),
            link: None,
            backfill_pending: false,
            body: Vec::new(),
        },
        HttpResponse {
            status: 422,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: br#"{"error":"invalid"}"#.to_vec(),
        },
    ]);

    assert!(matches!(
        block_on(instance.delete_filter("1")),
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        block_on(instance.delete_filter("1")),
        Err(Error::RateLimited { retry_after_s: 60 })
    ));
    assert!(matches!(
        block_on(instance.delete_filter("1")),
        Err(Error::Status {
            status: 422,
            message
        }) if message == "invalid"
    ));
}

/// A JSON body sent with `application/json`.
fn request_json(request: &RecordedRequest) -> Value {
    assert_eq!(
        request.header("content-type"),
        Some("application/json"),
        "{} {}",
        request.method,
        request.url
    );
    serde_json::from_slice(request.body.as_deref().unwrap_or_default()).expect("json body")
}

#[test]
fn filter_writes_send_json_with_keywords_and_integer_expires_in() {
    let (instance, requests) = instance_with(vec![
        ok_json(MINIMAL_FILTER_JSON),
        ok_json(MINIMAL_FILTER_JSON),
    ]);
    let mut draft = FilterDraft::new("Spoilers")
        .contexts(vec![FilterContext::Home])
        .action(FilterAction::Warn)
        .keywords(vec!["cat".to_owned(), "dog".to_owned()])
        .whole_word(true);
    draft.expires_in = Some("3600".to_owned());

    block_on(instance.create_filter(&draft)).expect("create_filter");
    block_on(instance.update_filter("7", &draft)).expect("update_filter");

    let recorded = requests.borrow();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].url, "https://mastodon.example/api/v2/filters");
    assert_eq!(recorded[1].method, "PUT");
    assert_eq!(recorded[1].url, "https://mastodon.example/api/v2/filters/7");
    // The shape `nodus-backend`'s `FilterRequest` deserializes: one object per phrase,
    // each with its own `whole_word`, and `expires_in` as a number of seconds. Both
    // servers ignore the other's spelling of the phrase list.
    let expected = serde_json::json!({
        "title": "Spoilers",
        "context": ["home"],
        "filter_action": "warn",
        "expires_in": 3600,
        "keywords": [
            { "keyword": "cat", "whole_word": true },
            { "keyword": "dog", "whole_word": true },
        ],
        "keywords_attributes": [
            { "keyword": "cat", "whole_word": true },
            { "keyword": "dog", "whole_word": true },
        ],
    });
    for req in recorded.iter() {
        let body = request_json(req);
        assert_eq!(body, expected);
        assert!(
            body.get("whole_word").is_none(),
            "top-level whole_word must not be sent: {body}"
        );
    }
}

#[test]
fn a_filter_expiry_that_is_not_whole_seconds_is_refused_before_sending() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_FILTER_JSON)]);
    let mut draft = FilterDraft::new("Spoilers");
    draft.expires_in = Some("one hour".to_owned());

    let error = block_on(instance.create_filter(&draft)).expect_err("bad expiry");
    assert!(
        matches!(error, Error::Decode(ref message) if message.contains("expires_in")),
        "expected a decode error naming expires_in, got {error:?}"
    );
    assert!(requests.borrow().is_empty(), "no request should be sent");
}

#[test]
fn update_profile_sends_bot_and_discoverable_fields() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_ACCOUNT_JSON)]);
    let update = ProfileUpdate {
        display_name: Some("Alice".to_owned()),
        note: Some("Hello".to_owned()),
        locked: Some(true),
        bot: Some(true),
        discoverable: Some(false),
        avatar: None,
        header: None,
        fields: None,
        tags: None,
        avatar_image: None,
        header_image: None,
    };

    block_on(instance.update_profile(&update)).expect("update_profile");

    let recorded = requests.borrow();
    let pairs = recorded[0].form_pairs();
    assert!(pairs.contains(&("display_name".to_owned(), "Alice".to_owned())));
    assert!(pairs.contains(&("note".to_owned(), "Hello".to_owned())));
    assert!(pairs.contains(&("locked".to_owned(), "true".to_owned())));
    assert!(pairs.contains(&("bot".to_owned(), "true".to_owned())));
    assert!(pairs.contains(&("discoverable".to_owned(), "false".to_owned())));
}

#[test]
fn update_profile_sends_uploaded_pictures_by_id() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_ACCOUNT_JSON)]);
    let update = ProfileUpdate::new().avatar("media-1").header("media-2");

    block_on(instance.update_profile(&update)).expect("update_profile");

    let recorded = requests.borrow();
    let pairs = recorded[0].form_pairs();
    assert!(pairs.contains(&("avatar".to_owned(), "media-1".to_owned())));
    assert!(pairs.contains(&("header".to_owned(), "media-2".to_owned())));
    assert!(!pairs.iter().any(|(key, _)| key == "display_name"));
}

#[test]
fn update_profile_without_fields_keeps_the_form_body() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_ACCOUNT_JSON)]);
    let update = ProfileUpdate::new().display_name("Alice").note("Hello");

    block_on(instance.update_profile(&update)).expect("update_profile");

    let recorded = requests.borrow();
    let request = &recorded[0];
    assert_eq!(
        request.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(
        request.form_pairs(),
        vec![
            ("display_name".to_owned(), "Alice".to_owned()),
            ("note".to_owned(), "Hello".to_owned()),
        ]
    );
}

#[test]
fn update_profile_sends_an_empty_field_list_as_json() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_ACCOUNT_JSON)]);
    let update = ProfileUpdate::new()
        .display_name("Alice")
        .fields(Vec::new());

    block_on(instance.update_profile(&update)).expect("update_profile");

    let recorded = requests.borrow();
    let request = &recorded[0];
    assert_eq!(request.header("content-type"), Some("application/json"));
    let body: Value =
        serde_json::from_slice(request.body.as_deref().unwrap_or_default()).expect("json body");
    assert_eq!(body["display_name"], "Alice");
    assert_eq!(body["fields"], serde_json::json!([]));
    assert_eq!(body["fields_attributes"], serde_json::json!([]));
    assert!(body.get("note").is_none());
}

#[test]
fn update_profile_sends_six_metadata_rows_in_order() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_ACCOUNT_JSON)]);
    let fields: Vec<ProfileField> = (1..=6)
        .map(|row| ProfileField::new(format!("Row {row}"), format!("value {row}")))
        .collect();
    let update = ProfileUpdate::new().fields(fields);

    block_on(instance.update_profile(&update)).expect("update_profile");

    let recorded = requests.borrow();
    let body: Value =
        serde_json::from_slice(recorded[0].body.as_deref().unwrap_or_default()).expect("json body");
    let rows = body["fields"].as_array().expect("fields array");
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0]["name"], "Row 1");
    assert_eq!(rows[5]["name"], "Row 6");
    assert_eq!(rows[5]["value"], "value 6");
    assert_eq!(body["fields_attributes"], body["fields"]);
}

#[test]
fn update_profile_sends_tags_as_json() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_ACCOUNT_JSON)]);
    let update = ProfileUpdate::new()
        .display_name("Alice")
        .tags(vec!["rust".to_owned(), "foss".to_owned()]);

    block_on(instance.update_profile(&update)).expect("update_profile");

    let recorded = requests.borrow();
    assert_eq!(recorded.len(), 1);
    let body = request_json(&recorded[0]);
    assert_eq!(recorded[0].method, "PATCH");
    assert_eq!(
        recorded[0].url,
        "https://mastodon.example/api/v1/accounts/update_credentials"
    );
    assert_eq!(body["display_name"], "Alice");
    assert_eq!(body["tags"], serde_json::json!(["rust", "foss"]));
    assert!(body.get("fields").is_none());
    assert!(body.get("fields_attributes").is_none());
}

#[test]
fn update_profile_sends_empty_tags_list_to_clear_them() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_ACCOUNT_JSON)]);
    let update = ProfileUpdate::new().tags(Vec::new());

    block_on(instance.update_profile(&update)).expect("update_profile");

    let recorded = requests.borrow();
    assert_eq!(recorded.len(), 1);
    let body = request_json(&recorded[0]);
    assert_eq!(body, serde_json::json!({ "tags": [] }));
}

#[test]
fn update_profile_sends_upload_and_tags_in_two_requests() {
    let (instance, requests) = instance_with(vec![
        ok_json(MINIMAL_ACCOUNT_JSON),
        ok_json(MINIMAL_ACCOUNT_JSON),
    ]);
    let update = ProfileUpdate::new()
        .display_name("Alice")
        .avatar_image(ProfileImage::new(b"avatar-bytes", "image/png"))
        .tags(vec!["rust".to_owned()]);

    block_on(instance.update_profile(&update)).expect("update_profile");

    let recorded = requests.borrow();
    assert_eq!(recorded.len(), 2, "upload and tags need two PATCH requests");
    for request in recorded.iter() {
        assert_eq!(request.method, "PATCH");
        assert_eq!(
            request.url,
            "https://mastodon.example/api/v1/accounts/update_credentials"
        );
    }
    let content_type = recorded[0]
        .header("content-type")
        .expect("multipart content type");
    assert!(content_type.starts_with("multipart/form-data; boundary="));
    let upload_body = String::from_utf8_lossy(recorded[0].body.as_deref().unwrap_or_default());
    assert!(upload_body.contains("name=\"display_name\""));
    assert!(upload_body.contains("avatar-bytes"));
    assert!(!upload_body.contains("rust"));

    let body = request_json(&recorded[1]);
    assert_eq!(body, serde_json::json!({ "tags": ["rust"] }));
}

#[test]
fn update_profile_sends_upload_and_metadata_rows_in_two_requests() {
    let (instance, requests) = instance_with(vec![
        ok_json(MINIMAL_ACCOUNT_JSON),
        ok_json(MINIMAL_ACCOUNT_JSON),
    ]);
    let update = ProfileUpdate::new()
        .display_name("Alice")
        .avatar_image(ProfileImage::new(b"avatar-bytes", "image/png"))
        .fields(vec![
            ProfileField::new("Website", "https://alice.test")
                .verified_at("2026-11-01T00:00:00.000Z"),
        ]);

    block_on(instance.update_profile(&update)).expect("update_profile");

    let recorded = requests.borrow();
    assert_eq!(recorded.len(), 2, "upload and rows need two PATCH requests");
    for request in recorded.iter() {
        assert_eq!(request.method, "PATCH");
        assert_eq!(
            request.url,
            "https://mastodon.example/api/v1/accounts/update_credentials"
        );
    }
    let content_type = recorded[0]
        .header("content-type")
        .expect("multipart content type");
    assert!(content_type.starts_with("multipart/form-data; boundary="));
    let upload_body = String::from_utf8_lossy(recorded[0].body.as_deref().unwrap_or_default());
    assert!(upload_body.contains("name=\"display_name\""));
    assert!(upload_body.contains("avatar-bytes"));
    assert!(!upload_body.contains("Website"));

    let body = request_json(&recorded[1]);
    let rows = body["fields"].as_array().expect("fields array");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "Website");
    assert_eq!(rows[0]["value"], "https://alice.test");
    assert!(
        rows[0].get("verified_at").is_none(),
        "verified_at must not be echoed in a write: {body}"
    );
    assert_eq!(body["fields_attributes"], body["fields"]);
    assert!(body.get("display_name").is_none());
}

#[test]
fn update_profile_json_omits_verified_at_from_metadata_rows() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_ACCOUNT_JSON)]);
    let update = ProfileUpdate::new().fields(vec![
        ProfileField::new("Website", "https://alice.test").verified_at("2026-11-01T00:00:00.000Z"),
    ]);

    block_on(instance.update_profile(&update)).expect("update_profile");

    let recorded = requests.borrow();
    assert_eq!(recorded.len(), 1);
    let body = request_json(&recorded[0]);
    for key in ["fields", "fields_attributes"] {
        let rows = body[key].as_array().expect("rows array");
        assert_eq!(rows[0]["name"], "Website");
        assert_eq!(rows[0]["value"], "https://alice.test");
        assert!(
            rows[0].get("verified_at").is_none(),
            "{key} must not echo verified_at: {body}"
        );
    }
}

#[test]
fn edit_status_sends_all_draft_fields_and_clears_cw_and_sensitive() {
    let (instance, requests) = instance_with(vec![
        ok_json(MINIMAL_STATUS_JSON),
        ok_json(MINIMAL_STATUS_JSON),
    ]);

    let full_draft = Draft {
        text: "edited".to_owned(),
        visibility: Visibility::Unlisted,
        in_reply_to_id: None,
        idempotency_key: None,
        media_ids: vec!["m1".to_owned(), "m2".to_owned()],
        spoiler_text: "cw".to_owned(),
        sensitive: true,
        poll: Some(
            PollDraft::new(vec!["yes".to_owned(), "no".to_owned()], 3600)
                .multiple(true)
                .hide_totals(true),
        ),
        language: Some("de".to_owned()),
        place: None,
        event: None,
        group_id: None,
    };
    block_on(instance.edit_status("10", &full_draft)).expect("edit_status full");

    let clear_draft = Draft::text("cleared", Visibility::Public);
    block_on(instance.edit_status("10", &clear_draft)).expect("edit_status clear");

    let recorded = requests.borrow();
    let full_pairs = recorded[0].form_pairs();
    assert!(full_pairs.contains(&("media_ids[]".to_owned(), "m1".to_owned())));
    assert!(full_pairs.contains(&("media_ids[]".to_owned(), "m2".to_owned())));
    assert!(full_pairs.contains(&("language".to_owned(), "de".to_owned())));
    assert!(full_pairs.contains(&("spoiler_text".to_owned(), "cw".to_owned())));
    assert!(full_pairs.contains(&("sensitive".to_owned(), "true".to_owned())));
    assert!(full_pairs.contains(&("poll[options][]".to_owned(), "yes".to_owned())));
    assert!(full_pairs.contains(&("poll[options][]".to_owned(), "no".to_owned())));
    assert!(full_pairs.contains(&("poll[expires_in]".to_owned(), "3600".to_owned())));
    assert!(full_pairs.contains(&("poll[multiple]".to_owned(), "true".to_owned())));
    assert!(full_pairs.contains(&("poll[hide_totals]".to_owned(), "true".to_owned())));

    let clear_pairs = recorded[1].form_pairs();
    assert!(
        clear_pairs.contains(&("spoiler_text".to_owned(), String::new())),
        "clearing CW must send empty spoiler_text: {clear_pairs:?}"
    );
    assert!(
        clear_pairs.contains(&("sensitive".to_owned(), "false".to_owned())),
        "unmarking sensitive must send sensitive=false: {clear_pairs:?}"
    );
}

#[test]
fn schedule_sends_language_poll_and_idempotency_key() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_SCHEDULED_JSON)]);
    let draft = Draft {
        text: "later".to_owned(),
        visibility: Visibility::Public,
        in_reply_to_id: Some("99".to_owned()),
        idempotency_key: Some("idem-key-1".to_owned()),
        media_ids: vec!["m1".to_owned()],
        spoiler_text: "cw".to_owned(),
        sensitive: true,
        poll: Some(
            PollDraft::new(vec!["one".to_owned(), "two".to_owned()], 600)
                .multiple(true)
                .hide_totals(true),
        ),
        language: Some("fr".to_owned()),
        place: None,
        event: None,
        group_id: None,
    };

    block_on(instance.schedule(&draft, "2026-12-01T12:00:00Z")).expect("schedule");

    let recorded = requests.borrow();
    let pairs = recorded[0].form_pairs();
    assert!(pairs.contains(&("in_reply_to_id".to_owned(), "99".to_owned())));
    assert!(pairs.contains(&("media_ids[]".to_owned(), "m1".to_owned())));
    assert!(pairs.contains(&("spoiler_text".to_owned(), "cw".to_owned())));
    assert!(pairs.contains(&("sensitive".to_owned(), "true".to_owned())));
    assert!(pairs.contains(&("language".to_owned(), "fr".to_owned())));
    assert!(pairs.contains(&("poll[options][]".to_owned(), "one".to_owned())));
    assert!(pairs.contains(&("poll[options][]".to_owned(), "two".to_owned())));
    assert!(pairs.contains(&("poll[expires_in]".to_owned(), "600".to_owned())));
    assert!(pairs.contains(&("poll[multiple]".to_owned(), "true".to_owned())));
    assert!(pairs.contains(&("poll[hide_totals]".to_owned(), "true".to_owned())));
    assert!(pairs.contains(&("scheduled_at".to_owned(), "2026-12-01T12:00:00Z".to_owned())));
    assert_eq!(recorded[0].header("Idempotency-Key"), Some("idem-key-1"));
}

#[test]
fn post_status_sends_draft_fields_and_idempotency_key() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_STATUS_JSON)]);
    let draft = Draft {
        text: "hello".to_owned(),
        visibility: Visibility::Public,
        in_reply_to_id: Some("12".to_owned()),
        idempotency_key: Some("post-idem-1".to_owned()),
        media_ids: vec!["m1".to_owned()],
        spoiler_text: String::new(),
        sensitive: false,
        poll: None,
        language: Some("en".to_owned()),
        place: None,
        event: None,
        group_id: None,
    };

    block_on(instance.post_status(&draft)).expect("post_status");

    let recorded = requests.borrow();
    let pairs = recorded[0].form_pairs();
    assert!(pairs.contains(&("status".to_owned(), "hello".to_owned())));
    assert!(pairs.contains(&("in_reply_to_id".to_owned(), "12".to_owned())));
    assert!(pairs.contains(&("media_ids[]".to_owned(), "m1".to_owned())));
    assert!(pairs.contains(&("language".to_owned(), "en".to_owned())));
    assert!(!pairs.iter().any(|(k, _)| k == "spoiler_text"));
    assert!(!pairs.iter().any(|(k, _)| k == "sensitive"));
    assert_eq!(recorded[0].header("Idempotency-Key"), Some("post-idem-1"));
}

#[test]
fn post_status_sends_place_and_event_as_json() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_STATUS_JSON)]);
    let draft = Draft {
        text: "see you there".to_owned(),
        visibility: Visibility::Public,
        in_reply_to_id: None,
        idempotency_key: Some("post-place-event".to_owned()),
        media_ids: Vec::new(),
        spoiler_text: String::new(),
        sensitive: false,
        poll: None,
        language: None,
        place: Some(Place {
            name: "Rust Camp".to_owned(),
            latitude: Some(59.91),
            longitude: Some(10.75),
            url: None,
        }),
        event: Some(EventDraft {
            start_time: "2026-12-01T18:00:00Z".to_owned(),
            end_time: Some("2026-12-01T21:00:00Z".to_owned()),
        }),
        group_id: None,
    };

    block_on(instance.post_status(&draft)).expect("post_status with place and event");

    let recorded = requests.borrow();
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].url, "https://mastodon.example/api/v1/statuses");
    assert_eq!(
        recorded[0].header("Idempotency-Key"),
        Some("post-place-event")
    );
    let body = request_json(&recorded[0]);
    assert_eq!(body["status"], "see you there");
    assert_eq!(body["place"]["name"], "Rust Camp");
    assert_eq!(body["place"]["latitude"], 59.91);
    assert_eq!(body["place"]["longitude"], 10.75);
    assert!(body["place"].get("url").is_none(), "{body}");
    assert_eq!(body["event"]["start_time"], "2026-12-01T18:00:00Z");
    assert_eq!(body["event"]["end_time"], "2026-12-01T21:00:00Z");
    assert!(body.get("language").is_none(), "{body}");
}

#[test]
fn post_status_sends_group_id_as_json() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_STATUS_JSON)]);
    let draft = Draft {
        text: "group post".to_owned(),
        visibility: Visibility::Private,
        in_reply_to_id: None,
        idempotency_key: Some("group-1".to_owned()),
        media_ids: Vec::new(),
        spoiler_text: String::new(),
        sensitive: false,
        poll: None,
        language: None,
        place: None,
        event: None,
        group_id: Some("g1".to_owned()),
    };

    block_on(instance.post_status(&draft)).expect("post_status with group");

    let recorded = requests.borrow();
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].header("content-type"), Some("application/json"));
    let body = request_json(&recorded[0]);
    assert_eq!(body["group_id"], "g1");
    assert_eq!(body["visibility"], "private");
    assert_eq!(recorded[0].header("Idempotency-Key"), Some("group-1"));
}

#[test]
fn attendance_posts_choice_and_decodes_the_updated_status() {
    let (instance, requests) = instance_with(vec![ok_json(
        r#"{
            "id": "10",
            "created_at": "2026-01-01T00:00:00Z",
            "content": "event",
            "visibility": "public",
            "account": {"id": "1", "acct": "alice", "display_name": "Alice"},
            "event": {
                "start_time": "2026-12-01T18:00:00Z",
                "will_attend": 1,
                "might_attend": 0,
                "will_not_attend": 0,
                "viewer_attendance": "will_attend"
            }
        }"#,
    )]);

    let status = block_on(instance.attend("10", Some(Attendance::WillAttend))).expect("attend");
    assert_eq!(
        status
            .event
            .as_ref()
            .and_then(|event| event.viewer_attendance),
        Some(Attendance::WillAttend)
    );

    let recorded = requests.borrow();
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(
        recorded[0].url,
        "https://mastodon.example/api/v1/statuses/10/attendance"
    );
    assert_eq!(
        request_json(&recorded[0]),
        serde_json::json!({ "attendance": "will_attend" })
    );
}

#[test]
fn attendance_none_posts_clear_and_decodes_the_updated_status() {
    let (instance, requests) = instance_with(vec![ok_json(
        r#"{
            "id": "10",
            "created_at": "2026-01-01T00:00:00Z",
            "content": "event",
            "visibility": "public",
            "account": {"id": "1", "acct": "alice", "display_name": "Alice"},
            "event": {
                "start_time": "2026-12-01T18:00:00Z",
                "will_attend": 0,
                "might_attend": 0,
                "will_not_attend": 0
            }
        }"#,
    )]);

    let status = block_on(instance.attend("10", None)).expect("clear attendance");
    assert_eq!(
        status
            .event
            .as_ref()
            .and_then(|event| event.viewer_attendance),
        None
    );

    let recorded = requests.borrow();
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(
        recorded[0].url,
        "https://mastodon.example/api/v1/statuses/10/attendance"
    );
    assert_eq!(
        request_json(&recorded[0]),
        serde_json::json!({ "attendance": "clear" })
    );
}

#[test]
fn markers_read_asks_only_for_the_requested_timelines() {
    let (instance, requests) = instance_with(vec![ok_json(
        r#"{"home":{"last_read_id":"42","version":3},"notifications":{"last_read_id":"9"}}"#,
    )]);

    let markers = block_on(nodus_client_core::actions::MarkerActions::markers(
        &instance,
        &[MarkerTimeline::Notifications],
    ))
    .expect("markers");
    assert_eq!(
        markers
            .get(MarkerTimeline::Notifications)
            .map(|marker| marker.last_read_id.as_str()),
        Some("9")
    );

    let recorded = requests.borrow();
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(
        recorded[0].url,
        "https://mastodon.example/api/v1/markers?timeline%5B%5D=notifications"
    );
}

#[test]
fn markers_write_names_each_timeline_in_a_json_object() {
    let (instance, requests) = instance_with(vec![ok_json(
        r#"{"home":{"last_read_id":"42","version":4}}"#,
    )]);

    let updates = [
        MarkerUpdate::new(MarkerTimeline::Home, "42").version(4),
        MarkerUpdate::new(MarkerTimeline::Notifications, "9"),
    ];
    block_on(instance.save_markers(&updates)).expect("save_markers");

    let recorded = requests.borrow();
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].url, "https://mastodon.example/api/v1/markers");
    // `BTreeMap<String, MarkerInput>` on the server: the version of a marker that did
    // not name one is left out rather than sent as `null`.
    assert_eq!(
        request_json(&recorded[0]),
        serde_json::json!({
            "home": { "last_read_id": "42", "version": 4 },
            "notifications": { "last_read_id": "9" },
        })
    );
}

#[test]
fn media_writes_send_only_the_member_they_change_as_json() {
    let media_json = r#"{"id":"9","type":"image","description":"alt","sensitive":true}"#;
    let (instance, requests) = instance_with(vec![ok_json(media_json), ok_json(media_json)]);

    block_on(instance.update_media("9", "alt")).expect("update_media");
    block_on(instance.set_media_sensitive("9", true)).expect("set_media_sensitive");

    let recorded = requests.borrow();
    assert_eq!(recorded.len(), 2);
    for req in recorded.iter() {
        assert_eq!(req.method, "PUT");
        assert_eq!(req.url, "https://mastodon.example/api/v1/media/9");
    }
    // `MediaUpdate` leaves an absent member as the one the server already holds, so a
    // description edit must not send `sensitive` and a sensitivity toggle must not send
    // the description.
    assert_eq!(
        request_json(&recorded[0]),
        serde_json::json!({ "description": "alt" })
    );
    assert_eq!(
        request_json(&recorded[1]),
        serde_json::json!({ "sensitive": true })
    );
}

#[test]
fn feature_tag_sends_the_bare_name_as_a_json_object() {
    let (instance, requests) = instance_with(vec![ok_json(
        r#"{"id":"1","name":"rust","statuses_count":0}"#,
    )]);

    block_on(instance.feature_tag("#rust")).expect("feature_tag");

    let recorded = requests.borrow();
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(
        recorded[0].url,
        "https://mastodon.example/api/v1/featured_tags"
    );
    assert_eq!(
        request_json(&recorded[0]),
        serde_json::json!({ "name": "rust" })
    );
}

#[test]
fn tag_endpoints_address_the_tag_by_name_and_encode_it() {
    let (instance, requests) = instance_with(vec![
        ok_json("[]"),
        ok_json(r#"{"name":"rust","following":false}"#),
        ok_json(r#"{"name":"rust","following":true}"#),
        ok_json(r#"{"name":"rust","following":false}"#),
    ]);

    block_on(instance.own_featured_tags()).expect("own_featured_tags");
    block_on(instance.tag("#rust")).expect("tag");
    block_on(instance.follow_tag("#rust")).expect("follow_tag");
    block_on(instance.unfollow_tag("#rust")).expect("unfollow_tag");

    let recorded = requests.borrow();
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(
        recorded[0].url,
        "https://mastodon.example/api/v1/featured_tags"
    );
    assert_eq!(
        recorded[1].url,
        "https://mastodon.example/api/v1/tags/%23rust"
    );
    assert_eq!(
        recorded[2].url,
        "https://mastodon.example/api/v1/tags/%23rust/follow"
    );
    assert_eq!(recorded[2].method, "POST");
    assert_eq!(
        recorded[3].url,
        "https://mastodon.example/api/v1/tags/%23rust/unfollow"
    );
}

#[test]
fn filter_v1_writes_every_context_as_a_repeated_field() {
    let (instance, requests) = instance_with(vec![
        ok_json("[]"),
        ok_json(MINIMAL_FILTER_V1_JSON),
        ok_json(MINIMAL_FILTER_V1_JSON),
        ok_empty(200),
    ]);
    let draft = FilterV1Draft::new("spoiler")
        .contexts(vec![FilterContext::Home, FilterContext::Public])
        .action(FilterAction::Hide)
        .whole_word(true);

    block_on(instance.filters_v1()).expect("filters_v1");
    block_on(instance.create_filter_v1(&draft)).expect("create_filter_v1");
    block_on(instance.update_filter_v1("7", &draft)).expect("update_filter_v1");
    block_on(instance.delete_filter_v1("7")).expect("delete_filter_v1");

    let recorded = requests.borrow();
    assert_eq!(recorded[0].url, "https://mastodon.example/api/v1/filters");
    assert_eq!(recorded[1].method, "POST");
    assert_eq!(recorded[1].url, "https://mastodon.example/api/v1/filters");
    assert_eq!(recorded[1].form_pairs(), expected_v1_form());
    assert_eq!(recorded[2].method, "PUT");
    assert_eq!(recorded[2].url, "https://mastodon.example/api/v1/filters/7");
    assert_eq!(recorded[2].form_pairs(), expected_v1_form());
    assert_eq!(recorded[3].method, "DELETE");
    assert_eq!(recorded[3].url, "https://mastodon.example/api/v1/filters/7");
}

fn expected_v1_form() -> Vec<(String, String)> {
    vec![
        ("phrase".to_owned(), "spoiler".to_owned()),
        ("context[]".to_owned(), "home".to_owned()),
        ("context[]".to_owned(), "public".to_owned()),
        ("irreversible".to_owned(), "true".to_owned()),
        ("whole_word".to_owned(), "true".to_owned()),
    ]
}

#[test]
fn update_profile_uploads_images_as_multipart_parts() {
    let (instance, requests) = instance_with(vec![ok_json(MINIMAL_ACCOUNT_JSON)]);
    let update = ProfileUpdate {
        display_name: Some("Alice".to_owned()),
        note: None,
        locked: None,
        bot: None,
        discoverable: None,
        avatar: None,
        header: None,
        fields: None,
        tags: None,
        avatar_image: Some(ProfileImage::new(b"avatar-bytes", "image/png")),
        header_image: None,
    };

    block_on(instance.update_profile(&update)).expect("update_profile");

    let recorded = requests.borrow();
    let request = &recorded[0];
    assert_eq!(request.method, "PATCH");
    let content_type = request.header("content-type").expect("content type");
    assert!(content_type.starts_with("multipart/form-data; boundary="));
    let body = String::from_utf8_lossy(request.body.as_deref().unwrap_or_default());
    assert!(body.contains("name=\"display_name\""));
    assert!(body.contains("name=\"avatar\"; filename=\"avatar\""));
    assert!(body.contains("Content-Type: image/png"));
    assert!(body.contains("avatar-bytes"));
}

#[test]
fn discovery_endpoints_carry_their_limit() {
    let (instance, requests) = instance_with(vec![
        ok_json(&format!(
            r#"[{{"account":{MINIMAL_ACCOUNT_JSON},"source":"staff"}}]"#
        )),
        ok_json(r#"[{"url":"https://example.com/a","title":"A","type":"link"}]"#),
    ]);

    let suggestions = block_on(instance.suggestions(5)).expect("suggestions");
    assert_eq!(suggestions.len(), 1);
    let links = block_on(instance.trending_links(3)).expect("trending_links");
    assert_eq!(links.len(), 1);

    let recorded = requests.borrow();
    assert_eq!(
        recorded[0].url,
        "https://mastodon.example/api/v2/suggestions?limit=5"
    );
    assert_eq!(
        recorded[1].url,
        "https://mastodon.example/api/v1/trends/links?limit=3"
    );
}

#[test]
fn parity_endpoints_map_a_rejected_write_to_the_server_message() {
    let rejected = || HttpResponse {
        status: 422,
        retry_after_s: None,
        link: None,
        backfill_pending: false,
        body: br#"{"error":"invalid"}"#.to_vec(),
    };
    let (instance, _) = instance_with(vec![
        rejected(),
        rejected(),
        rejected(),
        rejected(),
        rejected(),
        rejected(),
        rejected(),
        rejected(),
        rejected(),
        rejected(),
        rejected(),
        rejected(),
        rejected(),
    ]);
    let draft = FilterV1Draft::new("spoiler");
    let updates = [MarkerUpdate::new(MarkerTimeline::Home, "42")];
    let profile = ProfileUpdate {
        display_name: Some("Alice".to_owned()),
        ..ProfileUpdate::default()
    };

    let rejected = |result: Result<()>| {
        matches!(
            result,
            Err(Error::Status {
                status: 422,
                ref message
            }) if message == "invalid"
        )
    };
    assert!(rejected(
        block_on(nodus_client_core::actions::MarkerActions::markers(
            &instance,
            &[MarkerTimeline::Home]
        ))
        .map(|_| ())
    ));
    assert!(rejected(
        block_on(instance.save_markers(&updates)).map(|_| ())
    ));
    assert!(rejected(block_on(instance.own_featured_tags()).map(|_| ())));
    assert!(rejected(block_on(instance.tag("rust")).map(|_| ())));
    assert!(rejected(block_on(instance.follow_tag("rust")).map(|_| ())));
    assert!(rejected(
        block_on(instance.unfollow_tag("rust")).map(|_| ())
    ));
    assert!(rejected(block_on(instance.filters_v1()).map(|_| ())));
    assert!(rejected(
        block_on(instance.create_filter_v1(&draft)).map(|_| ())
    ));
    assert!(rejected(
        block_on(instance.update_filter_v1("7", &draft)).map(|_| ())
    ));
    assert!(rejected(block_on(instance.delete_filter_v1("7"))));
    assert!(rejected(
        block_on(instance.update_profile(&profile)).map(|_| ())
    ));
    assert!(rejected(block_on(instance.suggestions(5)).map(|_| ())));
    assert!(rejected(block_on(instance.trending_links(3)).map(|_| ())));
}

const PREFERENCES_JSON: &str = r#"{"posting:default:visibility":"public","posting:default:sensitive":true,"posting:default:language":null,"posting:default:quote_policy":"public","reading:expand:media":"default","reading:expand:spoilers":false,"reading:autoplay:gifs":false,"notification:email":true,"notification:report":true}"#;

#[test]
fn update_preferences_puts_only_the_changed_keys_and_decodes_the_whole_map() {
    let (instance, requests) = instance_with(vec![ok_json(PREFERENCES_JSON)]);
    let current = Preferences::default();
    let mut desired = current.clone();
    desired.posting_default_sensitive = true;
    let patch = PreferencesPatch::between(&current, &desired);

    let preferences = block_on(SettingsActions::update_preferences(&instance, &patch))
        .expect("update_preferences");
    assert!(preferences.posting_default_sensitive);
    assert_eq!(preferences.posting_default_visibility, Visibility::Public);

    let recorded = requests.borrow();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].method, "PUT");
    assert_eq!(
        recorded[0].url,
        "https://mastodon.example/api/v1/preferences"
    );
    let body: Value =
        serde_json::from_slice(recorded[0].body.as_deref().unwrap_or_default()).expect("JSON body");
    assert_eq!(body, serde_json::json!({"posting:default:sensitive": true}));
}

#[test]
fn update_preferences_maps_a_refused_key_to_a_typed_error() {
    let body = br#"{"error":"unknown preference: posting:default:typo"}"#.to_vec();
    let (instance, _) = instance_with(vec![HttpResponse {
        status: 422,
        retry_after_s: None,
        link: None,
        backfill_pending: false,
        body,
    }]);
    let patch = PreferencesPatch {
        posting_default_sensitive: Some(true),
        ..PreferencesPatch::default()
    };

    let error = block_on(SettingsActions::update_preferences(&instance, &patch))
        .expect_err("the server refused the key");
    assert!(matches!(
        error,
        Error::PreferenceRefused(PreferenceRefusal::UnknownKey { key })
            if key == "posting:default:typo"
    ));
}

#[test]
fn update_preferences_maps_a_refused_value_to_key_and_allowed_values() {
    let body = br#"{"error":"invalid value for posting:default:visibility: sideways; allowed values are public, unlisted, private and direct"}"#.to_vec();
    let (instance, _) = instance_with(vec![HttpResponse {
        status: 422,
        retry_after_s: None,
        link: None,
        backfill_pending: false,
        body,
    }]);
    let patch = PreferencesPatch {
        posting_default_visibility: Some(Visibility::Public),
        ..PreferencesPatch::default()
    };

    let error = block_on(SettingsActions::update_preferences(&instance, &patch))
        .expect_err("the server refused the value");
    assert!(matches!(
        error,
        Error::PreferenceRefused(PreferenceRefusal::InvalidValue {
            key,
            value,
            allowed,
        }) if key == "posting:default:visibility"
            && value == "sideways"
            && allowed == "public, unlisted, private and direct"
    ));
}

#[test]
fn sessions_reads_the_list_and_revokes_one_or_a_scope() {
    let sessions = ok_json(
        r#"[{"id":"7","created_at":"2026-01-01T00:00:00Z","last_used_at":null,"user_agent":"Firefox","ip":"203.0.113.0/24","current":true}]"#,
    );
    let (instance, requests) =
        instance_with(vec![sessions, ok_empty(204), ok_empty(204), ok_empty(204)]);

    let list = block_on(SessionActions::sessions(&instance)).expect("sessions");
    assert_eq!(list.len(), 1);
    assert!(list[0].current);
    assert_eq!(list[0].ip.as_deref(), Some("203.0.113.0/24"));

    block_on(SessionActions::revoke_session(&instance, "9")).expect("revoke one");
    block_on(SessionActions::revoke_other_sessions(&instance)).expect("revoke others");
    block_on(SessionActions::revoke_all_sessions(&instance)).expect("revoke all");

    let recorded = requests.borrow();
    assert_eq!(recorded.len(), 4);
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(
        recorded[0].url,
        "https://mastodon.example/api/v1/auth/sessions"
    );
    assert_eq!(
        recorded[1].url,
        "https://mastodon.example/api/v1/auth/sessions/9"
    );
    assert_eq!(recorded[1].method, "DELETE");
    assert_eq!(
        recorded[2].url,
        "https://mastodon.example/api/v1/auth/sessions?scope=others"
    );
    assert_eq!(
        recorded[3].url,
        "https://mastodon.example/api/v1/auth/sessions?scope=all"
    );
}

#[test]
fn move_account_posts_the_handle_and_reads_the_six_member_redirect() {
    let (instance, requests) = instance_with(vec![ok_json(
        r#"{
            "id": "1",
            "acct": "mover",
            "moved_to": {
                "id": "https://mastodon.example/users/heir",
                "uri": "https://mastodon.example/users/heir",
                "url": "https://mastodon.example/users/heir",
                "username": "heir",
                "acct": "heir@remote.test",
                "domain": "remote.test"
            }
        }"#,
    )]);

    let account = block_on(instance.move_account("heir@remote.test")).expect("move");
    let moved = account.moved_to.expect("redirect present");
    assert_eq!(moved.id, "https://mastodon.example/users/heir");
    assert_eq!(moved.acct, "heir@remote.test");

    let sent = requests.borrow();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "POST");
    assert_eq!(sent[0].url, "https://mastodon.example/api/v1/accounts/move");
    assert_eq!(
        sent[0].form_pairs(),
        vec![("acct".to_owned(), "heir@remote.test".to_owned())]
    );
}

#[test]
fn move_refusals_arrive_as_printable_migration_errors() {
    let cases = [
        (
            "The target account has not listed you in also_known_as, so it has not agreed to this move",
            MigrationRefusal::TargetDidNotConsent,
        ),
        (
            "This instance does not know that account",
            MigrationRefusal::UnknownAccount,
        ),
    ];
    for (sentence, expected) in cases {
        let body = serde_json::json!({ "error": sentence }).to_string();
        let (instance, _) = instance_with(vec![HttpResponse {
            status: 422,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: body.into_bytes(),
        }]);

        let error = block_on(instance.move_account("heir@remote.test"))
            .expect_err("the server refused the move");
        assert_eq!(
            error.to_string(),
            format!("account migration refused: {expected}")
        );
        assert!(matches!(
            error,
            Error::MigrationRefused(refusal) if refusal == expected
        ));
    }
}

#[test]
fn aliases_read_add_and_remove_use_the_accounts_aliases_route() {
    let (instance, requests) = instance_with(vec![
        ok_json(r#"[{"id":"https://mastodon.example/users/heir","accounts":[]}]"#),
        ok_json(r#"{"id":"9","accounts":[{"id":"9","acct":"heir@remote.test"}]}"#),
        ok_empty(204),
    ]);

    let listed = block_on(instance.aliases()).expect("aliases");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "https://mastodon.example/users/heir");
    assert_eq!(listed[0].accounts, []);

    let added = block_on(instance.add_alias("heir@remote.test")).expect("add");
    assert_eq!(added.id, "9");
    assert_eq!(added.accounts[0].acct, "heir@remote.test");

    block_on(instance.remove_alias("9")).expect("remove");

    let sent = requests.borrow();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0].method, "GET");
    assert_eq!(
        sent[0].url,
        "https://mastodon.example/api/v1/accounts/aliases"
    );
    assert_eq!(sent[1].method, "POST");
    assert_eq!(
        sent[1].url,
        "https://mastodon.example/api/v1/accounts/aliases"
    );
    assert_eq!(
        sent[1].form_pairs(),
        vec![("acct".to_owned(), "heir@remote.test".to_owned())]
    );
    assert_eq!(sent[2].method, "DELETE");
    assert_eq!(
        sent[2].url,
        "https://mastodon.example/api/v1/accounts/aliases/9"
    );
}

#[test]
fn account_statuses_query_forwards_pinned_profile_posts() {
    let (instance, requests) = instance_with(vec![ok_json("[]")]);

    block_on(instance.account_statuses_query(
        &LocalId("42".to_owned()),
        &crate::model::ProfilePostQuery::pinned(),
        crate::model::PageParams::first(10),
    ))
    .expect("pinned statuses");

    let sent = requests.borrow();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "GET");
    assert_eq!(
        sent[0].url,
        "https://mastodon.example/api/v1/accounts/42/statuses?limit=10&pinned=true"
    );
}
