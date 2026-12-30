//! The approval queue, invites and registration policy over the REST transport.

use crate::actions::RegistrationActions;
use crate::model::{AdminAccount, Invite, RegistrationPolicy};
use crate::rest::{RestInstance, Transport};
use crate::{Error, Result};

impl<T: Transport> RegistrationActions for RestInstance<T> {
    type Error = Error;

    async fn pending_accounts(&self, limit: u16) -> Result<Vec<AdminAccount>> {
        // `/api/v2/admin/accounts` and not v1: v1 has boolean switches (`local`,
        // `silenced`, …) but no `status` filter, so `?status=pending` there is silently
        // ignored and the queue lists **every** local account — approved ones included,
        // which is what a moderator reported seeing.
        //
        // `status=pending` is only meaningful on a server that requires approval; one that
        // does not answers with an empty list, which is the correct answer here.
        let mut url = self.url("/api/v2/admin/accounts")?;
        url.query_pairs_mut()
            .append_pair("origin", "local")
            .append_pair("status", "pending")
            .append_pair("limit", &limit.to_string());
        self.fetch(self.get(url)).await
    }

    async fn approve_account(&self, id: &str) -> Result<AdminAccount> {
        self.decide(id, "approve").await
    }

    async fn reject_account(&self, id: &str) -> Result<AdminAccount> {
        self.decide(id, "reject").await
    }

    async fn invites(&self) -> Result<Vec<Invite>> {
        let url = self.url("/api/v1/admin/invites")?;
        self.fetch(self.get(url)).await
    }

    async fn create_invite(
        &self,
        max_uses: i32,
        expires_in_hours: Option<i64>,
        note: &str,
    ) -> Result<Invite> {
        let url = self.url("/api/v1/admin/invites")?;
        let body = serde_json::json!({
            "max_uses": max_uses,
            "expires_in_hours": expires_in_hours,
            "note": note,
        });
        let request = self.post_body(url, "application/json", body.to_string().into_bytes());
        self.fetch(request).await
    }

    async fn revoke_invite(&self, id: &str) -> Result<()> {
        let url = self.url_segments(&["api", "v1", "admin", "invites", id])?;
        self.send_empty(self.delete(url)).await
    }

    async fn registration_policy(&self) -> Result<RegistrationPolicy> {
        let url = self.url("/api/v1/admin/registration-policy")?;
        self.fetch(self.get(url)).await
    }

    async fn save_registration_policy(
        &self,
        policy: &RegistrationPolicy,
    ) -> Result<RegistrationPolicy> {
        let url = self.url("/api/v1/admin/registration-policy")?;
        let body = serde_json::json!({
            "registrations_open": policy.registrations_open,
            "approval_required": policy.approval_required,
            "require_email_confirmation": policy.require_email_confirmation,
            "invites_enabled": policy.invites_enabled,
        });
        let request = self.put_body(url, body.to_string().into_bytes());
        self.fetch(request).await
    }
}

impl<T: Transport> RestInstance<T> {
    /// Approve and reject differ only in the last path segment.
    async fn decide(&self, id: &str, decision: &str) -> Result<AdminAccount> {
        let url = self.url_segments(&["api", "v1", "admin", "accounts", id, decision])?;
        self.fetch(self.post(url)).await
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use std::rc::Rc;

    use serde_json::{Value, json};

    use super::*;
    use crate::rest::{HttpRequest, HttpResponse};

    #[derive(Clone)]
    struct Captured {
        method: String,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
    }

    impl Captured {
        fn json(&self) -> Value {
            serde_json::from_slice(self.body.as_deref().unwrap_or_default()).expect("json body")
        }
    }

    /// Records every request and answers with scripted responses, defaulting to `[]`.
    #[derive(Clone, Default)]
    struct Recording {
        requests: Rc<RefCell<Vec<Captured>>>,
        responses: Rc<RefCell<std::collections::VecDeque<HttpResponse>>>,
    }

    impl Recording {
        fn with_responses(responses: impl IntoIterator<Item = HttpResponse>) -> Self {
            Self {
                requests: Rc::default(),
                responses: Rc::new(RefCell::new(responses.into_iter().collect())),
            }
        }
    }

    impl Transport for Recording {
        fn send(
            &self,
            request: HttpRequest,
        ) -> impl core::future::Future<Output = Result<HttpResponse>> {
            self.requests.borrow_mut().push(Captured {
                method: request.method.as_str().to_owned(),
                url: request.url.to_string(),
                headers: request.headers,
                body: request.body,
            });
            let response =
                self.responses
                    .borrow_mut()
                    .pop_front()
                    .unwrap_or_else(|| HttpResponse {
                        status: 200,
                        retry_after_s: None,
                        link: None,
                        backfill_pending: false,
                        body: b"[]".to_vec(),
                    });
            core::future::ready(Ok(response))
        }
    }

    fn json_response(status: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: body.as_bytes().to_vec(),
        }
    }

    fn empty_response(status: u16) -> HttpResponse {
        HttpResponse {
            status,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: Vec::new(),
        }
    }

    fn instance() -> (RestInstance<Recording>, Rc<RefCell<Vec<Captured>>>) {
        instance_with(Vec::new())
    }

    fn instance_with(
        responses: Vec<HttpResponse>,
    ) -> (RestInstance<Recording>, Rc<RefCell<Vec<Captured>>>) {
        let recording = Recording::with_responses(responses);
        let seen = Rc::clone(&recording.requests);
        let instance = crate::Instance::parse("https://mastodon.example").expect("valid host");
        (
            RestInstance::with_transport(&instance, "token", recording),
            seen,
        )
    }

    fn block_on<F: core::future::Future>(future: F) -> F::Output {
        let mut future = core::pin::pin!(future);
        let mut context = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut context) {
            core::task::Poll::Ready(output) => output,
            core::task::Poll::Pending => panic!("the recording transport never pends"),
        }
    }

    #[test]
    fn the_approval_queue_asks_v2_where_status_is_a_filter() {
        let (instance, seen) = instance();
        block_on(instance.pending_accounts(20)).expect("recorded");
        let first = seen.borrow()[0].url.clone();
        assert!(
            first.starts_with(
                "https://mastodon.example/api/v2/admin/accounts?origin=local&status=pending"
            ),
            "the queue needs the v2 `status` filter, got {first}"
        );
    }

    #[test]
    fn invites_lists_and_decodes_the_admin_document() {
        let (instance, seen) = instance_with(vec![json_response(
            200,
            r#"[{"id":"inv-1","code":"abc234","url":"https://mastodon.example/auth/register?invite=abc234","created_by":"admin-1","max_uses":5,"uses":2,"expires_at":"2026-12-01T00:00:00Z","note":"welcome","created_at":"2026-11-01T00:00:00Z"}]"#,
        )]);

        let invites = block_on(instance.invites()).expect("invites decode");
        assert_eq!(invites.len(), 1);
        assert_eq!(invites[0].id, "inv-1");
        assert_eq!(invites[0].code, "abc234");
        assert_eq!(invites[0].max_uses, 5);
        assert_eq!(invites[0].uses, 2);
        assert_eq!(
            invites[0].expires_at.as_deref(),
            Some("2026-12-01T00:00:00Z")
        );
        assert_eq!(invites[0].note, "welcome");

        let recorded = seen.borrow();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].method, "GET");
        assert_eq!(
            recorded[0].url,
            "https://mastodon.example/api/v1/admin/invites"
        );
        assert!(recorded[0].body.is_none());
    }

    #[test]
    fn create_invite_posts_the_json_contract_and_accepts_201() {
        let (instance, seen) = instance_with(vec![json_response(
            201,
            r#"{"id":"inv-2","code":"xyz789","url":"https://mastodon.example/auth/register?invite=xyz789","max_uses":3,"expires_in_hours":null,"uses":0,"note":"hello"}"#,
        )]);

        let invite = block_on(instance.create_invite(3, Some(24), "hello")).expect("created");
        assert_eq!(invite.id, "inv-2");
        assert_eq!(invite.code, "xyz789");
        assert_eq!(invite.max_uses, 3);

        let recorded = seen.borrow();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].method, "POST");
        assert_eq!(
            recorded[0].url,
            "https://mastodon.example/api/v1/admin/invites"
        );
        assert_eq!(
            recorded[0]
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .map(|(_, value)| value.as_str()),
            Some("application/json")
        );
        assert_eq!(
            recorded[0].json(),
            json!({
                "max_uses": 3,
                "expires_in_hours": 24,
                "note": "hello",
            })
        );
    }

    #[test]
    fn revoke_invite_deletes_the_named_invite_and_accepts_204() {
        let (instance, seen) = instance_with(vec![empty_response(204)]);

        block_on(instance.revoke_invite("inv-2")).expect("revoked");

        let recorded = seen.borrow();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].method, "DELETE");
        assert_eq!(
            recorded[0].url,
            "https://mastodon.example/api/v1/admin/invites/inv-2"
        );
        assert!(recorded[0].body.is_none());
    }

    #[test]
    fn registration_policy_reads_and_saves_only_the_policy_flags() {
        let (instance, seen) = instance_with(vec![
            json_response(
                200,
                r#"{"registrations_open":true,"approval_required":false,"require_email_confirmation":true,"invites_enabled":true,"updated_at":"2026-11-02T00:00:00Z","updated_by":"admin-1"}"#,
            ),
            json_response(
                200,
                r#"{"registrations_open":false,"approval_required":true,"require_email_confirmation":false,"invites_enabled":false,"updated_at":"2026-11-03T00:00:00Z","updated_by":"admin-2"}"#,
            ),
        ]);

        let policy = block_on(instance.registration_policy()).expect("policy read");
        assert!(policy.registrations_open);
        assert!(!policy.approval_required);
        assert!(policy.require_email_confirmation);
        assert!(policy.invites_enabled);
        assert_eq!(policy.updated_at.as_deref(), Some("2026-11-02T00:00:00Z"));
        assert_eq!(policy.updated_by.as_deref(), Some("admin-1"));

        let saved = block_on(instance.save_registration_policy(&policy)).expect("policy saved");
        assert_eq!(saved.updated_at.as_deref(), Some("2026-11-03T00:00:00Z"));

        let recorded = seen.borrow();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].method, "GET");
        assert_eq!(
            recorded[0].url,
            "https://mastodon.example/api/v1/admin/registration-policy"
        );
        assert_eq!(recorded[1].method, "PUT");
        assert_eq!(
            recorded[1].url,
            "https://mastodon.example/api/v1/admin/registration-policy"
        );
        assert_eq!(
            recorded[1].json(),
            json!({
                "registrations_open": true,
                "approval_required": false,
                "require_email_confirmation": true,
                "invites_enabled": true,
            }),
            "updated_at/updated_by must not be written back"
        );
    }
}
