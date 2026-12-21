use std::sync::{Mutex, PoisonError};

use laravel::context::{self, Context};
use laravel::model::{create, model};
use laravel::time::Timestamp;
use laravel_core::context::Internals as _;
use serde_json::{Value, json};

use crate::{central, impersonation};

const ACTOR: &str = "laravel_organization.actor";

/// The request's IP address, in the context's own memory, which a queued job's context doesn't
/// get, so a job's payload, and a failed job's row, never hold it.
#[derive(Default)]
struct RequestIp(Mutex<Option<String>>);

/// One sensitive action in an organization, in the `organization_audit` table: an
/// impersonation started or stopped, a role changed, ownership transferred, a member removed.
///
/// ```no_run
/// use laravel_organization::Audit;
///
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// for entry in acme.audit().order_by(Audit::id).get().await? {
///     println!("{} by {:?} on {:?} from {:?}", entry.action, entry.actor_id, entry.target_id, entry.ip);
/// }
/// # Ok(()) }
/// ```
///
/// It's kept in the central database, and an organization's
/// [export](crate::Organization::export) and [purge](crate::Organization::purge) take its rows.
#[model(table = "organization_audit")]
#[derive(serde::Deserialize)]
pub struct Audit {
    /// The entry's key.
    pub id: i64,
    /// The organization it happened in.
    pub organization_id: i64,
    /// What happened: `impersonation.started`, `impersonation.stopped`, `role.changed`,
    /// `ownership.transferred` or `member.removed`.
    pub action: String,
    /// Who did it: the signed-in user, or the impersonator for an impersonation. `None` outside a
    /// request, as in a console command.
    pub actor_id: Option<i64>,
    /// The user it was done to.
    pub target_id: Option<i64>,
    /// What else there is to know, such as a role change's `from` and `to`, and
    /// `impersonated_by` for an action taken while impersonating.
    #[default]
    pub details: Value,
    /// The IP address of the request it was written in; `None` outside one, as in a queued job,
    /// which doesn't carry the address of the request that dispatched it.
    pub ip: Option<String>,
    /// When it happened.
    pub created_at: Timestamp,
}

/// Keeps who made the request and from where, for the entries written while it runs.
pub(crate) fn remember_request(actor: Option<i64>, ip: String) {
    if let Some(actor) = actor {
        context::add_hidden(ACTOR, actor);
    }
    if let Some(context) = Context::current() {
        let remembered = context.local::<RequestIp>();
        *remembered.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(ip);
    }
}

/// Writes an entry. The actor is `actor`, else the user the request signed in.
pub(crate) async fn record(
    organization_id: i64,
    action: &str,
    actor: Option<i64>,
    target: Option<i64>,
    mut details: Value,
) -> laravel::Result<()> {
    let in_request = Context::current().is_some();
    let actor = actor.or_else(|| in_request.then(|| context::get_hidden(ACTOR)).flatten());
    let ip = Context::current().and_then(|context| {
        let remembered = context.local::<RequestIp>();
        let ip = remembered.0.lock().unwrap_or_else(PoisonError::into_inner);
        ip.clone()
    });
    if let Some(impersonation) = impersonation()
        && actor == Some(impersonation.user_id)
    {
        details["impersonated_by"] = json!(impersonation.impersonator_id);
    }
    central(|| {
        create!(Audit {
            organization_id,
            action,
            actor_id: actor,
            target_id: target,
            details: details,
            ip,
        })
    })
    .await
    .map(drop)
}
