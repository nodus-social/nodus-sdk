//! Groups over the REST transport.
//!
//! Every verb is JSON: the group, member and channel writes carry structured fields that a
//! form encoding cannot spell without a bracket parser on the other end.

use crate::actions::GroupActions;
use crate::model::{
    ChannelDraft, GroupChannel, GroupChannelMessage, GroupDraft, GroupDto, GroupMember, GroupPatch,
    GroupRole, Page, PageParams, Status,
};
use crate::rest::{RestInstance, Transport};
use crate::{Error, Result};

/// The request body adding one account to a group.
#[derive(serde::Serialize)]
struct AddMember<'a> {
    account_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<GroupRole>,
}

/// The request body changing one member's role.
#[derive(serde::Serialize)]
struct MemberRole {
    role: GroupRole,
}

/// The request body posting one channel message.
#[derive(serde::Serialize)]
struct ChannelMessage<'a> {
    content: &'a str,
}

fn json_body<T: serde::Serialize>(value: &T) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|error| Error::Decode(error.to_string()))
}

impl<T: Transport> GroupActions for RestInstance<T> {
    type Error = Error;

    async fn groups(&self) -> Result<Vec<GroupDto>> {
        let url = self.url("/api/v1/groups")?;
        self.fetch(self.get(url)).await
    }

    async fn group(&self, id: &str) -> Result<GroupDto> {
        let url = self.url_segments(&["api", "v1", "groups", id])?;
        self.fetch(self.get(url)).await
    }

    async fn create_group(&self, draft: &GroupDraft) -> Result<GroupDto> {
        let url = self.url("/api/v1/groups")?;
        let body = json_body(draft)?;
        self.fetch(self.post_body(url, "application/json", body))
            .await
    }

    async fn update_group(&self, id: &str, patch: &GroupPatch) -> Result<GroupDto> {
        let url = self.url_segments(&["api", "v1", "groups", id])?;
        let body = json_body(patch)?;
        self.fetch(self.patch_body(url, "application/json", body))
            .await
    }

    async fn delete_group(&self, id: &str) -> Result<()> {
        let url = self.url_segments(&["api", "v1", "groups", id])?;
        self.send_empty(self.delete(url)).await
    }

    async fn group_members(&self, id: &str) -> Result<Vec<GroupMember>> {
        let url = self.url_segments(&["api", "v1", "groups", id, "members"])?;
        self.fetch(self.get(url)).await
    }

    async fn add_group_member(
        &self,
        group_id: &str,
        account_id: &str,
        role: Option<GroupRole>,
    ) -> Result<GroupMember> {
        let url = self.url_segments(&["api", "v1", "groups", group_id, "members"])?;
        let body = json_body(&AddMember { account_id, role })?;
        self.fetch(self.post_body(url, "application/json", body))
            .await
    }

    async fn update_group_member(
        &self,
        group_id: &str,
        account_id: &str,
        role: GroupRole,
    ) -> Result<GroupMember> {
        let url = self.url_segments(&["api", "v1", "groups", group_id, "members", account_id])?;
        let body = json_body(&MemberRole { role })?;
        self.fetch(self.patch_body(url, "application/json", body))
            .await
    }

    async fn remove_group_member(&self, group_id: &str, account_id: &str) -> Result<()> {
        let url = self.url_segments(&["api", "v1", "groups", group_id, "members", account_id])?;
        self.send_empty(self.delete(url)).await
    }

    async fn group_statuses(&self, id: &str, params: PageParams) -> Result<Page<Status>> {
        let url = self.page_url_segments(&["api", "v1", "groups", id, "statuses"], &params)?;
        self.fetch_page(self.get(url), &params).await
    }

    async fn group_channels(&self, id: &str) -> Result<Vec<GroupChannel>> {
        let url = self.url_segments(&["api", "v1", "groups", id, "channels"])?;
        self.fetch(self.get(url)).await
    }

    async fn create_group_channel(
        &self,
        group_id: &str,
        draft: &ChannelDraft,
    ) -> Result<GroupChannel> {
        let url = self.url_segments(&["api", "v1", "groups", group_id, "channels"])?;
        let body = json_body(draft)?;
        self.fetch(self.post_body(url, "application/json", body))
            .await
    }

    async fn delete_group_channel(&self, group_id: &str, channel_id: &str) -> Result<()> {
        let url = self.url_segments(&["api", "v1", "groups", group_id, "channels", channel_id])?;
        self.send_empty(self.delete(url)).await
    }

    async fn group_channel_messages(
        &self,
        group_id: &str,
        channel_id: &str,
        params: PageParams,
    ) -> Result<Page<GroupChannelMessage>> {
        let url = self.page_url_segments(
            &[
                "api", "v1", "groups", group_id, "channels", channel_id, "messages",
            ],
            &params,
        )?;
        self.fetch_page(self.get(url), &params).await
    }

    async fn post_group_channel_message(
        &self,
        group_id: &str,
        channel_id: &str,
        content: &str,
    ) -> Result<GroupChannelMessage> {
        let url = self.url_segments(&[
            "api", "v1", "groups", group_id, "channels", channel_id, "messages",
        ])?;
        let body = json_body(&ChannelMessage { content })?;
        self.fetch(self.post_body(url, "application/json", body))
            .await
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use serde_json::Value;

    use crate::Instance;
    use crate::actions::GroupActions;
    use crate::model::{
        ChannelDraft, GroupDraft, GroupPatch, GroupRole, GroupVisibility, PageParams,
    };
    use crate::rest::{HttpRequest, HttpResponse, RestInstance, Transport};

    #[derive(Clone)]
    struct Recorded {
        method: String,
        url: String,
        content_type: Option<String>,
        body: Option<Vec<u8>>,
    }

    #[derive(Clone, Default)]
    struct Mock(
        Rc<RefCell<Vec<Recorded>>>,
        Rc<RefCell<VecDeque<HttpResponse>>>,
    );

    impl Transport for Mock {
        fn send(
            &self,
            request: HttpRequest,
        ) -> impl core::future::Future<Output = crate::Result<HttpResponse>> {
            self.0.borrow_mut().push(Recorded {
                method: request.method.as_str().to_owned(),
                url: request.url.to_string(),
                content_type: request
                    .headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                    .map(|(_, value)| value.clone()),
                body: request.body,
            });
            let response = self
                .1
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| HttpResponse {
                    status: 200,
                    retry_after_s: None,
                    link: None,
                    backfill_pending: false,
                    body: b"{}".to_vec(),
                });
            core::future::ready(Ok(response))
        }
    }

    fn ok(json: &str) -> HttpResponse {
        HttpResponse {
            status: 200,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: json.as_bytes().to_vec(),
        }
    }

    fn instance(json: &str) -> (RestInstance<Mock>, Rc<RefCell<Vec<Recorded>>>) {
        let mock = Mock(Rc::default(), Rc::new(RefCell::new([ok(json)].into())));
        let seen = Rc::clone(&mock.0);
        let base = Instance::parse("https://mastodon.example").expect("valid host");
        (RestInstance::with_transport(&base, "token", mock), seen)
    }

    fn block_on<F: core::future::Future>(future: F) -> F::Output {
        let mut future = core::pin::pin!(future);
        let mut context = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut context) {
            core::task::Poll::Ready(output) => output,
            core::task::Poll::Pending => panic!("the mock transport never pends"),
        }
    }

    fn json_of(request: &Recorded) -> Value {
        assert_eq!(
            request.content_type.as_deref(),
            Some("application/json"),
            "{}",
            request.url
        );
        serde_json::from_slice(request.body.as_deref().unwrap_or_default()).expect("json body")
    }

    #[test]
    fn create_group_posts_json_to_the_groups_collection() {
        let (client, seen) = instance(r#"{"id":"g1"}"#);
        let draft = GroupDraft {
            name: "Rust".to_owned(),
            description: "Systems".to_owned(),
            visibility: GroupVisibility::Private,
            channel: None,
        };
        let created = block_on(client.create_group(&draft)).expect("created group");
        assert_eq!(created.id, "g1");

        let requests = seen.borrow();
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].url, "https://mastodon.example/api/v1/groups");
        let body = json_of(&requests[0]);
        assert_eq!(body["name"], "Rust");
        assert_eq!(body["description"], "Systems");
        assert_eq!(body["visibility"], "private");
        assert!(body.get("channel").is_none());
    }

    #[test]
    fn create_group_includes_initial_channel_when_set() {
        let (client, seen) = instance(r#"{"id":"g1"}"#);
        let draft = GroupDraft {
            name: "Rust".to_owned(),
            description: "Systems".to_owned(),
            visibility: GroupVisibility::Public,
            channel: Some("general".to_owned()),
        };
        block_on(client.create_group(&draft)).expect("created group");

        let requests = seen.borrow();
        let body = json_of(&requests[0]);
        assert_eq!(body["channel"], "general");
    }

    #[test]
    fn update_group_patches_only_the_named_fields() {
        let (client, seen) = instance(r#"{"id":"g1"}"#);
        let patch = GroupPatch {
            description: Some("New".to_owned()),
            ..GroupPatch::default()
        };
        block_on(client.update_group("g1", &patch)).expect("updated");
        let requests = seen.borrow();
        assert_eq!(requests[0].method, "PATCH");
        assert_eq!(requests[0].url, "https://mastodon.example/api/v1/groups/g1");
        assert_eq!(
            json_of(&requests[0]),
            serde_json::json!({"description": "New"})
        );
    }

    #[test]
    fn member_verbs_use_group_and_account_segments_and_json_roles() {
        let member = r#"{"account":{"id":"a2","acct":"bob","display_name":"Bob"},"role":"admin"}"#;
        let (client, seen) = instance(member);
        let added =
            block_on(client.add_group_member("g1", "a2", Some(GroupRole::Admin))).expect("added");
        assert_eq!(added.role, GroupRole::Admin);
        {
            let requests = seen.borrow();
            assert_eq!(requests[0].method, "POST");
            assert_eq!(
                requests[0].url,
                "https://mastodon.example/api/v1/groups/g1/members"
            );
            assert_eq!(
                json_of(&requests[0]),
                serde_json::json!({"account_id": "a2", "role": "admin"})
            );
        }

        let (client, seen) = instance(member);
        block_on(client.update_group_member("g1", "a2", GroupRole::Member)).expect("updated");
        let requests = seen.borrow();
        assert_eq!(requests[0].method, "PATCH");
        assert_eq!(
            requests[0].url,
            "https://mastodon.example/api/v1/groups/g1/members/a2"
        );
        assert_eq!(json_of(&requests[0]), serde_json::json!({"role": "member"}));
    }

    #[test]
    fn remove_group_member_deletes_the_member_segment() {
        let (client, seen) = instance("");
        block_on(client.remove_group_member("g1", "a2")).expect("removed");
        let requests = seen.borrow();
        assert_eq!(requests[0].method, "DELETE");
        assert_eq!(
            requests[0].url,
            "https://mastodon.example/api/v1/groups/g1/members/a2"
        );
    }

    #[test]
    fn group_statuses_page_through_the_group_statuses_endpoint() {
        let status = r#"[{"id":"s1","created_at":"2026-01-01T00:00:00Z","content":"<p>hi</p>","visibility":"private","account":{"id":"a2","acct":"bob","display_name":"Bob"},"group_id":"g1"}]"#;
        let (client, seen) = instance(status);
        let page =
            block_on(client.group_statuses("g1", PageParams::after("9", 10))).expect("statuses");
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].group_id.as_deref(), Some("g1"));
        let requests = seen.borrow();
        assert_eq!(requests[0].method, "GET");
        assert_eq!(
            requests[0].url,
            "https://mastodon.example/api/v1/groups/g1/statuses?limit=10&max_id=9"
        );
    }

    #[test]
    fn channel_and_message_verbs_use_the_channel_segments() {
        let channel = r#"{"id":"c1","group_id":"g1","name":"general"}"#;
        let (client, seen) = instance(channel);
        let draft = ChannelDraft {
            name: "general".to_owned(),
            description: "Chat".to_owned(),
        };
        let created = block_on(client.create_group_channel("g1", &draft)).expect("channel");
        assert_eq!(created.name, "general");
        {
            let requests = seen.borrow();
            assert_eq!(requests[0].method, "POST");
            assert_eq!(
                requests[0].url,
                "https://mastodon.example/api/v1/groups/g1/channels"
            );
            assert_eq!(
                json_of(&requests[0]),
                serde_json::json!({"name": "general", "description": "Chat"})
            );
        }

        let message = r#"{"id":"m1","channel_id":"c1","account":{"id":"a2","acct":"bob","display_name":"Bob"},"content":"hello"}"#;
        let (client, seen) = instance(message);
        let sent =
            block_on(client.post_group_channel_message("g1", "c1", "hello")).expect("message");
        assert_eq!(sent.content, "hello");
        let requests = seen.borrow();
        assert_eq!(requests[0].method, "POST");
        assert_eq!(
            requests[0].url,
            "https://mastodon.example/api/v1/groups/g1/channels/c1/messages"
        );
        assert_eq!(
            json_of(&requests[0]),
            serde_json::json!({"content": "hello"})
        );
    }

    #[test]
    fn delete_group_channel_deletes_the_channel_segment() {
        let (client, seen) = instance("");
        block_on(client.delete_group_channel("g1", "c1")).expect("deleted");
        let requests = seen.borrow();
        assert_eq!(requests[0].method, "DELETE");
        assert_eq!(
            requests[0].url,
            "https://mastodon.example/api/v1/groups/g1/channels/c1"
        );
    }
}
