//! Account migration on Misskey.
//!
//! Misskey has no alias endpoints. It publishes aliases as `alsoKnownAs` on the
//! signed-in user (`i`) and accepts them as a replacement list on `i/update`; a move is
//! `i/move` with `moveToAccount`. Each listed alias is stored as an account id, so
//! listing resolves every id back through `users/show` to give the caller account
//! documents rather than bare ids.

use nodus_client_core::actions::MigrationActions;
use nodus_client_core::model::{Account, AccountAlias, MigrationRefusal};
use nodus_client_core::rest::{HttpResponse, Transport};
use nodus_client_core::{Error, Result};
use serde_json::{Value, json};

use crate::{MisskeyInstance, convert};

impl<T: Transport> MigrationActions for MisskeyInstance<T> {
    type Error = Error;

    async fn move_account(&self, acct: &str) -> Result<Account> {
        self.migration_call("/api/i/move", json!({ "moveToAccount": acct }))
            .await?;
        let me = self.call("/api/i", json!({})).await?;
        convert::account(&me).ok_or_else(|| Error::Decode("i is not an account".to_owned()))
    }

    async fn aliases(&self) -> Result<Vec<AccountAlias>> {
        let ids = self.alias_ids().await?;
        let mut aliases = Vec::with_capacity(ids.len());
        for id in ids {
            match user_by_body(self, json!({ "userId": id })).await {
                Ok(account) => aliases.push(AccountAlias {
                    id: account.id.clone(),
                    accounts: vec![account],
                }),
                // The id survived in `alsoKnownAs` after its account stopped resolving.
                // The list still has to render, so keep the id and say there is no
                // document for it rather than dropping an alias the profile publishes.
                Err(Error::Status { .. }) => aliases.push(AccountAlias {
                    id,
                    accounts: Vec::new(),
                }),
                Err(error) => return Err(error),
            }
        }
        Ok(aliases)
    }

    async fn add_alias(&self, acct: &str) -> Result<AccountAlias> {
        let ids = self.alias_ids().await?;
        let target = user_by_body(self, user_body(acct)).await?;
        if ids.contains(&target.id) {
            return Err(Error::MigrationRefused(
                MigrationRefusal::AliasAlreadyListed,
            ));
        }
        let mut handles = self.handles_for(&ids).await?;
        handles.push(acct.to_owned());
        self.migration_call("/api/i/update", json!({ "alsoKnownAs": handles }))
            .await?;
        Ok(AccountAlias {
            id: target.id.clone(),
            accounts: vec![target],
        })
    }

    async fn remove_alias(&self, id: &str) -> Result<()> {
        let ids = self.alias_ids().await?;
        if !ids.iter().any(|existing| existing == id) {
            return Err(Error::MigrationRefused(MigrationRefusal::AliasNotFound));
        }
        let remaining: Vec<String> = ids
            .iter()
            .filter(|existing| existing.as_str() != id)
            .cloned()
            .collect();
        let handles = self.handles_for(&remaining).await?;
        self.migration_call("/api/i/update", json!({ "alsoKnownAs": handles }))
            .await?;
        Ok(())
    }
}

impl<T: Transport> MisskeyInstance<T> {
    /// A migration write, translating Misskey's refusal codes before ordinary status mapping.
    ///
    /// Only migration endpoints get this translation: `NO_SUCH_USER` is Misskey's
    /// ordinary 404 on every lookup endpoint, so matching it globally would turn a
    /// missing user into a move refusal.
    async fn migration_call(&self, path: &str, body: Value) -> Result<Value> {
        let response = self.post(path, body).await?;
        if let Some(refusal) = refusal(&response) {
            return Err(Error::MigrationRefused(refusal));
        }
        self.finish(response)
    }

    /// Resolve existing `alsoKnownAs` ids into handles for an `i/update` rewrite.
    ///
    /// An id whose account no longer resolves is dropped: its handle is gone, so it
    /// cannot be sent back, and letting it fail the resolution would leave the list
    /// permanently unwritable.
    async fn handles_for(&self, ids: &[String]) -> Result<Vec<String>> {
        let mut handles = Vec::with_capacity(ids.len());
        for id in ids {
            match user_by_body(self, json!({ "userId": id })).await {
                Ok(account) => handles.push(account.acct),
                Err(Error::Status { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(handles)
    }

    /// The signed-in user's alias ids, as `i` reports them.
    async fn alias_ids(&self) -> Result<Vec<String>> {
        let me = self.call("/api/i", json!({})).await?;
        Ok(me
            .get("alsoKnownAs")
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default())
    }
}

/// Recognises a Misskey migration refusal code on a failed response.
fn refusal(response: &HttpResponse) -> Option<MigrationRefusal> {
    if (200..=299).contains(&response.status) {
        return None;
    }
    serde_json::from_slice::<Value>(&response.body)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/code")
                .and_then(Value::as_str)
                .and_then(MigrationRefusal::parse_misskey_code)
        })
}

/// Resolve one user through `users/show`.
async fn user_by_body<T: Transport>(client: &MisskeyInstance<T>, body: Value) -> Result<Account> {
    let value = client.call("/api/users/show", body).await?;
    convert::account(&value).ok_or_else(|| Error::Decode("user is not an account".to_owned()))
}

/// `users/show` takes a local username without a host, and `username` + `host` otherwise.
fn user_body(acct: &str) -> Value {
    let acct = acct.strip_prefix('@').unwrap_or(acct);
    match acct.split_once('@') {
        Some((username, host)) => json!({ "username": username, "host": host }),
        None => json!({ "username": acct }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_alias_handle_splits_into_username_and_host() {
        assert_eq!(user_body("alice"), json!({ "username": "alice" }));
        assert_eq!(
            user_body("@alice@remote.test"),
            json!({ "username": "alice", "host": "remote.test" })
        );
    }
}
