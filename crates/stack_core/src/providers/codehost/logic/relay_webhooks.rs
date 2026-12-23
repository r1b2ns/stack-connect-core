//! What registering a repository for push does with the webhooks already on
//! it: the push relay's are told apart by the path they deliver to.

use reqwest::Url;

use crate::providers::codehost::kind::CodeHostKind;
use crate::providers::codehost::model::webhooks::CodeWebhook;

/// The webhook to update, and those to delete, so that one delivers to the
/// relay.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RelayWebhookPlan<'a> {
    /// Updated in place; without one a webhook is created.
    pub(crate) update: Option<&'a CodeWebhook>,
    /// `update` delivers to a relay no longer in use. Refused, a webhook is
    /// created and this one is deleted instead.
    pub(crate) reuses_leftover: bool,
    /// Relay webhooks no longer in use here, deleted once the right one is in
    /// place.
    pub(crate) delete: Vec<&'a CodeWebhook>,
}

impl<'a> RelayWebhookPlan<'a> {
    /// The plan for a webhook that delivers to `relay_url`:
    ///
    /// - the one that already does is updated, its copies deleted;
    /// - relay webhooks on another server are left over from a relay that is
    ///   gone: the first is reused when none delivers to `relay_url`, the rest
    ///   deleted;
    /// - relay webhooks on the same server with another id are left alone:
    ///   they may be another device's;
    /// - so is every webhook that is not the relay's.
    pub(crate) fn new(relay_url: &str, existing: &'a [CodeWebhook], host: CodeHostKind) -> Self {
        let delivers = |hook: &CodeWebhook| hook.url.as_deref() == Some(relay_url);
        let relay_origin = Url::parse(relay_url).ok().map(|url| url.origin());
        let mut exact = existing.iter().filter(|hook| delivers(hook));
        let mut leftovers = existing.iter().filter(|hook| {
            let url = hook.url.as_deref().and_then(relay_route);
            !delivers(hook)
                && url.is_some_and(|(route, url)| {
                    route_is_of(&route, host) && Some(url.origin()) != relay_origin
                })
        });
        if let Some(update) = exact.next() {
            return Self {
                update: Some(update),
                reuses_leftover: false,
                delete: exact.chain(leftovers).collect(),
            };
        }
        let update = leftovers.next();
        Self {
            update,
            reuses_leftover: update.is_some(),
            delete: leftovers.collect(),
        }
    }
}

/// The host part of the path of a relay webhook (`/ci/<host>/<uuid>`), and the
/// address; `None` for any other address.
fn relay_route(address: &str) -> Option<(String, Url)> {
    let url = Url::parse(address.trim()).ok()?;
    if !matches!(url.scheme(), "https" | "http") {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.collect();
    let ["ci", route, id] = segments[..] else {
        return None;
    };
    // Hyphenated only: what the relay gives.
    let is_uuid = id.len() == 36 && uuid::Uuid::try_parse(id).is_ok();
    let route = route.to_string();
    is_uuid.then_some((route, url))
}

fn route_is_of(route: &str, host: CodeHostKind) -> bool {
    match host {
        CodeHostKind::GitHub => route == "github",
        CodeHostKind::GitLab => route == "gitlab",
        // Its webhooks are listed for the whole organization: one of the relay
        // cannot be tied to a repository.
        CodeHostKind::AzureDevOps => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELAY: &str = "https://relay.example.com/ci/github/11111111-1111-4111-8111-111111111111";
    const SAME_RELAY: &str =
        "https://relay.example.com/ci/github/22222222-2222-4222-8222-222222222222";
    const OLD_RELAY: &str =
        "https://old.example.com/ci/github/33333333-3333-4333-8333-333333333333";

    fn hook(id: &str, url: &str) -> CodeWebhook {
        CodeWebhook {
            id: id.into(),
            url: Some(url.into()),
            events: vec![],
            is_active: true,
        }
    }

    /// The ids to update and to delete, and whether a leftover is reused.
    fn plan(existing: &[CodeWebhook], host: CodeHostKind) -> (Option<&str>, bool, Vec<&str>) {
        let plan = RelayWebhookPlan::new(RELAY, existing, host);
        (
            plan.update.map(|hook| hook.id.as_str()),
            plan.reuses_leftover,
            plan.delete.iter().map(|hook| hook.id.as_str()).collect(),
        )
    }

    #[test]
    fn nothing_there_creates_one() {
        assert_eq!(plan(&[], CodeHostKind::GitHub), (None, false, vec![]));
    }

    #[test]
    fn the_exact_one_is_updated_and_its_copies_and_leftovers_go() {
        let existing = [
            hook("1", OLD_RELAY),
            hook("2", RELAY),
            hook("3", RELAY),
            hook("4", SAME_RELAY),
            hook("5", "https://ci.example.com/hook"),
        ];
        assert_eq!(
            plan(&existing, CodeHostKind::GitHub),
            (Some("2"), false, vec!["3", "1"])
        );
    }

    #[test]
    fn a_leftover_is_reused_when_none_delivers_yet() {
        let existing = [hook("4", SAME_RELAY), hook("1", OLD_RELAY)];
        assert_eq!(
            plan(&existing, CodeHostKind::GitHub),
            (Some("1"), true, vec![])
        );
    }

    #[test]
    fn another_host_s_route_and_another_shape_are_not_the_relay_s() {
        let existing = [
            hook("1", &OLD_RELAY.replace("/github/", "/gitlab/")),
            hook("2", &format!("{OLD_RELAY}/more")),
            hook("3", "https://old.example.com/ci/github/not-a-uuid"),
            hook("4", "https://old.example.com/ci/github"),
            hook("5", "not an address"),
        ];
        assert_eq!(plan(&existing, CodeHostKind::GitHub), (None, false, vec![]));
        assert_eq!(
            plan(&existing, CodeHostKind::GitLab),
            (Some("1"), true, vec![])
        );
        assert_eq!(
            plan(&existing, CodeHostKind::AzureDevOps),
            (None, false, vec![])
        );
    }
}
