use laravel::broadcast::{Channel, Channels, PendingChannel};
use laravel::http::Request;

use crate::{Organization, models::membership, service_provider};

impl Organization {
    /// The organization's private channel `name`, as `organizations.acme.invoices`, for an
    /// event's [`broadcast_on`](laravel::broadcast::Broadcast::broadcast_on). Its members may
    /// subscribe once `routes/channels.rs` calls
    /// [`channel.organizations()`](OrganizationChannels::organizations).
    ///
    /// ```no_run
    /// use laravel::broadcast::{Broadcast, Channel};
    /// use laravel::event::Event;
    /// use laravel_organization::Organization;
    ///
    /// #[derive(Event)]
    /// #[event(broadcast)]
    /// pub struct InvoicePaid {
    ///     pub organization: Organization,
    ///     pub number: String,
    /// }
    ///
    /// impl Broadcast for InvoicePaid {
    ///     fn broadcast_on(&self) -> laravel::Result<Vec<Channel>> {
    ///         Ok(vec![self.organization.channel("invoices")?])
    ///     }
    /// }
    /// ```
    ///
    /// An event with an `organization` field names the same channel in its attribute, since a
    /// model formats as its route key, the slug:
    /// `#[event(broadcast(private = "organizations.{organization}.invoices"))]`.
    ///
    /// # Errors
    ///
    /// A name the framework refuses for a channel, such as one with a space.
    pub fn channel(&self, name: &str) -> laravel::Result<Channel> {
        Channel::private(self.channel_name(name))
    }

    /// Starts a one-off broadcast on the organization's private channel `name`, without an
    /// event.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.broadcast("exports")
    ///     .send("export.progress", serde_json::json!({ "percent": 75 }))
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn broadcast(&self, name: &str) -> PendingChannel {
        laravel::broadcast::private(self.channel_name(name))
    }

    fn channel_name(&self, name: &str) -> String {
        format!("organizations.{}.{name}", self.slug)
    }
}

/// The authorization of organizations' private channels, for `routes/channels.rs`:
///
/// ```no_run
/// use laravel::broadcast::Channels;
/// use laravel_organization::OrganizationChannels;
///
/// pub fn routes(channel: &mut Channels) {
///     channel.organizations();
/// }
/// ```
pub trait OrganizationChannels {
    /// Lets an organization's members, and only them, subscribe to `organizations.{slug}` and
    /// `organizations.{slug}.{name}`, the channels [`Organization::channel`] names. A trashed or
    /// suspended organization's channels refuse everyone.
    ///
    /// ```no_run
    /// # use laravel::broadcast::Channels;
    /// use laravel_organization::OrganizationChannels;
    ///
    /// # fn routes(channel: &mut Channels) {
    /// channel.organizations();
    /// # }
    /// ```
    ///
    /// For a channel with more parts, as `organizations.{organization}.invoices.{invoice}`,
    /// register your own handler that checks
    /// [`is_member_of`](crate::HasOrganizations::is_member_of).
    fn organizations(&mut self) -> &mut Self;
}

impl OrganizationChannels for Channels {
    fn organizations(&mut self) -> &mut Self {
        self.private("organizations.{organization}", member)
            .private("organizations.{organization}.{name}", member)
    }
}

/// Whether the signed-in user may hear the organization's channels.
async fn member(organization: Organization, request: Request) -> laravel::Result<bool> {
    let tenancy = service_provider::tenancy().await?;
    let Some(user) = (tenancy.users.current)(&request).await? else {
        return Ok(false);
    };
    Ok(!organization.trashed()
        && !organization.suspended()
        && membership::role_of(&organization, user).await?.is_some()
        && crate::tenancy::impersonation::reaches(&organization).await?)
}
