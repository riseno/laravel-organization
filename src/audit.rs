use laravel::context::{self, Context};
use laravel::model::{create, model};
use laravel::time::Timestamp;
use serde_json::{Value, json};

use crate::{belongs_to_organization, impersonation, without_organization_scope};

const ACTOR: &str = "laravel_organization.actor";
const IP: &str = "laravel_organization.ip";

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
/// It's a scoped model: `Audit::scoped()` reads the current organization's, and an organization's
/// [export](crate::Organization::export) and [purge](crate::Organization::purge) take its rows.
#[belongs_to_organization]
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
    /// The request's IP address.
    pub ip: Option<String>,
    /// When it happened.
    pub created_at: Timestamp,
}

/// Keeps who made the request and from where, for the entries written while it runs.
pub(crate) fn remember_request(actor: Option<i64>, ip: String) {
    if let Some(actor) = actor {
        context::add_hidden(ACTOR, actor);
    }
    context::add_hidden(IP, ip);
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
    let ip: Option<String> = in_request.then(|| context::get_hidden(IP)).flatten();
    if let Some(impersonation) = impersonation()
        && actor == Some(impersonation.user_id)
    {
        details["impersonated_by"] = json!(impersonation.impersonator_id);
    }
    without_organization_scope(create!(Audit {
        organization_id,
        action,
        actor_id: actor,
        target_id: target,
        details: details,
        ip,
    }))
    .await
    .map(drop)
}
