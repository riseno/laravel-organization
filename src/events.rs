//! The events each action dispatches.

use laravel::event::Event;

use crate::{Domain, Invitation, Organization, Project, Role};

/// An organization was created, by any create of the model: `create!(Organization { .. })`, its
/// builder, or a personal organization at sign-up.
///
/// It follows `laravel::model::Created<Organization>`, so `event::fake()` records that event
/// instead. Fake only this one with `event::fake().only::<OrganizationCreated>()`.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::OrganizationCreated;
///
/// #[listener]
/// pub async fn on_organization_created(event: Event<OrganizationCreated>) {
///     tracing::info!(?event, "OrganizationCreated");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct OrganizationCreated {
    /// The new organization.
    pub organization: Organization,
}

/// An organization was [trashed](Organization::trash).
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::OrganizationTrashed;
///
/// #[listener]
/// pub async fn on_organization_trashed(event: Event<OrganizationTrashed>) {
///     tracing::info!(?event, "OrganizationTrashed");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct OrganizationTrashed {
    /// The trashed organization.
    pub organization: Organization,
}

/// A trashed organization was [restored](Organization::restore).
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::OrganizationRestored;
///
/// #[listener]
/// pub async fn on_organization_restored(event: Event<OrganizationRestored>) {
///     tracing::info!(?event, "OrganizationRestored");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct OrganizationRestored {
    /// The restored organization.
    pub organization: Organization,
}

/// An organization was [suspended](Organization::suspend).
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::OrganizationSuspended;
///
/// #[listener]
/// pub async fn on_organization_suspended(event: Event<OrganizationSuspended>) {
///     tracing::info!(?event, "OrganizationSuspended");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct OrganizationSuspended {
    /// The suspended organization.
    pub organization: Organization,
}

/// An organization's suspension was [lifted](Organization::unsuspend).
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::OrganizationUnsuspended;
///
/// #[listener]
/// pub async fn on_organization_unsuspended(event: Event<OrganizationUnsuspended>) {
///     tracing::info!(?event, "OrganizationUnsuspended");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct OrganizationUnsuspended {
    /// The organization, active again.
    pub organization: Organization,
}

/// An organization and everything it had were [purged](Organization::purge), for good.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::OrganizationPurged;
///
/// #[listener]
/// pub async fn on_organization_purged(event: Event<OrganizationPurged>) {
///     tracing::info!(?event, "OrganizationPurged");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct OrganizationPurged {
    /// The organization as it was; its row is gone.
    pub organization: Organization,
}

/// An organization's rows were [exported](Organization::export).
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::OrganizationExported;
///
/// #[listener]
/// pub async fn on_organization_exported(event: Event<OrganizationExported>) {
///     tracing::info!(?event, "OrganizationExported");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct OrganizationExported {
    /// The exported organization.
    pub organization: Organization,
    /// The disk it was written to, when it wasn't the default disk.
    pub disk: Option<String>,
    /// The file it was written to, if it was.
    pub path: Option<String>,
}

/// A project was created, by any create of the model, as with [`OrganizationCreated`].
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::ProjectCreated;
///
/// #[listener]
/// pub async fn on_project_created(event: Event<ProjectCreated>) {
///     tracing::info!(?event, "ProjectCreated");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct ProjectCreated {
    /// The new project.
    pub project: Project,
}

/// A project was [trashed](Project::trash).
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::ProjectTrashed;
///
/// #[listener]
/// pub async fn on_project_trashed(event: Event<ProjectTrashed>) {
///     tracing::info!(?event, "ProjectTrashed");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct ProjectTrashed {
    /// The trashed project.
    pub project: Project,
}

/// A trashed project was [restored](Project::restore).
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::ProjectRestored;
///
/// #[listener]
/// pub async fn on_project_restored(event: Event<ProjectRestored>) {
///     tracing::info!(?event, "ProjectRestored");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct ProjectRestored {
    /// The restored project.
    pub project: Project,
}

/// Someone was invited by email, or an invitation link was made.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::MemberInvited;
///
/// #[listener]
/// pub async fn on_member_invited(event: Event<MemberInvited>) {
///     tracing::info!(?event, "MemberInvited");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct MemberInvited {
    /// The organization they're invited to.
    pub organization: Organization,
    /// The invitation, whose `email` is `None` for a link.
    pub invitation: Invitation,
}

/// The recipient of an email invitation declined it.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::InvitationDeclined;
///
/// #[listener]
/// pub async fn on_invitation_declined(event: Event<InvitationDeclined>) {
///     tracing::info!(?event, "InvitationDeclined");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct InvitationDeclined {
    /// The declined invitation.
    pub invitation: Invitation,
}

/// An invitation was revoked before it was used.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::InvitationRevoked;
///
/// #[listener]
/// pub async fn on_invitation_revoked(event: Event<InvitationRevoked>) {
///     tracing::info!(?event, "InvitationRevoked");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct InvitationRevoked {
    /// The revoked invitation.
    pub invitation: Invitation,
}

/// A user joined an organization, by accepting an invitation or through
/// [`add_member`](crate::Tenant::add_member).
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::MemberJoined;
///
/// #[listener]
/// pub async fn on_member_joined(event: Event<MemberJoined>) {
///     tracing::info!(?event, "MemberJoined");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct MemberJoined {
    /// The organization they joined.
    pub organization: Organization,
    /// The user's key.
    pub user_id: i64,
    /// Their role.
    pub role: Role,
    /// The invitation they accepted, if they joined through one.
    pub invitation: Option<Invitation>,
}

/// A user left an organization, through [`remove_member`](crate::Tenant::remove_member).
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::MemberRemoved;
///
/// #[listener]
/// pub async fn on_member_removed(event: Event<MemberRemoved>) {
///     tracing::info!(?event, "MemberRemoved");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct MemberRemoved {
    /// The organization they left.
    pub organization: Organization,
    /// The user's key.
    pub user_id: i64,
}

/// A member's role changed in an organization, or in a project by an override set or cleared.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::RoleChanged;
///
/// #[listener]
/// pub async fn on_role_changed(event: Event<RoleChanged>) {
///     tracing::info!(?event, "RoleChanged");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct RoleChanged {
    /// The organization the role is in.
    pub organization: Organization,
    /// The level the role changed at: `organization`, `project`, or an application's own.
    pub level: &'static str,
    /// The key of the organization, project or other tenant.
    pub tenant_id: i64,
    /// The user's key.
    pub user_id: i64,
    /// The role they had there.
    pub from: Role,
    /// The role they have now.
    pub to: Role,
}

/// An organization has a new owner.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::OwnershipTransferred;
///
/// #[listener]
/// pub async fn on_ownership_transferred(event: Event<OwnershipTransferred>) {
///     tracing::info!(?event, "OwnershipTransferred");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct OwnershipTransferred {
    /// The organization, with its new `owner_id`.
    pub organization: Organization,
    /// The previous owner's key, an admin now.
    pub from: i64,
    /// The new owner's key.
    pub to: i64,
}

/// An admin started [impersonating](crate::Impersonate::impersonate) a member.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::ImpersonationStarted;
///
/// #[listener]
/// pub async fn on_impersonation_started(event: Event<ImpersonationStarted>) {
///     tracing::info!(?event, "ImpersonationStarted");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct ImpersonationStarted {
    /// The organization it's in.
    pub organization: Organization,
    /// The admin's user key.
    pub impersonator_id: i64,
    /// The member's user key.
    pub user_id: i64,
}

/// An admin [left](crate::Impersonate::leave_impersonation) an impersonation.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::ImpersonationStopped;
///
/// #[listener]
/// pub async fn on_impersonation_stopped(event: Event<ImpersonationStopped>) {
///     tracing::info!(?event, "ImpersonationStopped");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct ImpersonationStopped {
    /// The organization it was in.
    pub organization: Organization,
    /// The admin's user key.
    pub impersonator_id: i64,
    /// The member's user key.
    pub user_id: i64,
}

/// A custom domain's TXT record was found, so the domain names its organization.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::DomainVerified;
///
/// #[listener]
/// pub async fn on_domain_verified(event: Event<DomainVerified>) {
///     tracing::info!(?event, "DomainVerified");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct DomainVerified {
    /// The organization it names.
    pub organization: Organization,
    /// The domain.
    pub domain: Domain,
}

/// A verified domain's TXT record is gone, so it names its organization no more.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::DomainUnverified;
///
/// #[listener]
/// pub async fn on_domain_unverified(event: Event<DomainUnverified>) {
///     tracing::info!(?event, "DomainUnverified");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct DomainUnverified {
    /// The organization it named.
    pub organization: Organization,
    /// The domain.
    pub domain: Domain,
}

/// A user [switched](crate::HasOrganizations::switch_to) to another organization.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel_organization::OrganizationSwitched;
///
/// #[listener]
/// pub async fn on_organization_switched(event: Event<OrganizationSwitched>) {
///     tracing::info!(?event, "OrganizationSwitched");
/// }
/// ```
#[derive(Clone, Debug, Event)]
pub struct OrganizationSwitched {
    /// The organization they switched to.
    pub organization: Organization,
    /// The user's key.
    pub user_id: i64,
}
