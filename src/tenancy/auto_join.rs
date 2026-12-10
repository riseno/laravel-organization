use futures_util::future::BoxFuture;
use laravel::model::update;

use crate::models::membership::{self, Member};
use crate::{
    Domain, Error, HasOrganizations, MemberJoined, Organization, Role, central, service_provider,
};

impl Organization {
    /// Lets users with a verified address at `domain`, one of the organization's verified
    /// [custom domains](Organization::domains), [join](HasOrganizations::join) it, as
    /// `Role::Member` unless you say otherwise. Await it to save:
    ///
    /// ```no_run
    /// use laravel_organization::Role;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.auto_join("acme.com").await?;
    /// acme.auto_join("acme.com").as_role(Role::Admin).at_signup().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// The domain must be verified, or any organization could claim `gmail.com` and collect its
    /// users.
    pub fn auto_join(&self, domain: impl Into<String>) -> AutoJoin {
        AutoJoin {
            organization: self.clone(),
            domain: domain.into(),
            role: Role::Member,
            at_signup: false,
        }
    }

    /// Stops users at `domain` from joining by themselves; the members who did stay.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.stop_auto_join("acme.com").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::DomainNotFound`] when the organization hasn't added the domain.
    pub async fn stop_auto_join(&self, domain: &str) -> laravel::Result<()> {
        let mut domain = self.domains().find_or_fail(domain).await?;
        central(|| {
            update!(domain {
                auto_join_role: None::<Role>,
                auto_join_at_signup: false
            })
        })
        .await
    }
}

/// Joining by email domain, which [`Organization::auto_join`] starts. Await it to save.
///
/// ```no_run
/// use laravel_organization::Role;
///
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// acme.auto_join("acme.com").as_role(Role::Member).at_signup().await?;
/// # Ok(()) }
/// ```
#[must_use = "joining by email domain does nothing until you await it"]
pub struct AutoJoin {
    organization: Organization,
    domain: String,
    role: Role,
    at_signup: bool,
}

impl AutoJoin {
    /// The role they join with: `Role::Member` unless you say otherwise.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.auto_join("acme.com").as_role(laravel_organization::Role::Admin).await?;
    /// # Ok(()) }
    /// ```
    pub fn as_role(mut self, role: impl Into<Role>) -> Self {
        self.role = role.into();
        self
    }

    /// Joins them by themselves, once their address is verified: when they sign up verified, or
    /// verify it later.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.auto_join("acme.com").at_signup().await?;
    /// # Ok(()) }
    /// ```
    pub fn at_signup(mut self) -> Self {
        self.at_signup = true;
        self
    }

    async fn save(self) -> laravel::Result<Domain> {
        let role = Role::from_name(self.role.name())?;
        if role == Role::Owner {
            return Err(Error::OwnerIsTransferred.into());
        }
        let mut domain = self
            .organization
            .domains()
            .find_or_fail(&self.domain)
            .await?;
        if !domain.verified() {
            return Err(Error::DomainNotVerified {
                domain: domain.domain,
            }
            .into());
        }
        let at_signup = self.at_signup;
        central(|| {
            update!(domain {
                auto_join_role: Some(role),
                auto_join_at_signup: at_signup
            })
        })
        .await?;
        Ok(domain)
    }
}

impl IntoFuture for AutoJoin {
    type Output = laravel::Result<Domain>;
    type IntoFuture = BoxFuture<'static, laravel::Result<Domain>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.save())
    }
}

/// The domain of the user's verified address, if they have one.
pub(crate) fn verified_domain<U: HasOrganizations>(user: &U) -> Option<String> {
    if !user.email_verified() {
        return None;
    }
    let email = user.invitation_email()?;
    let (_, domain) = email.trim().rsplit_once('@')?;
    Some(domain.to_ascii_lowercase())
}

/// The verified domain users at `domain` join by, and its organization's, if they're active.
pub(crate) async fn joinable(domain: &str) -> laravel::Result<Option<(Domain, Organization)>> {
    let found = central(|| {
        Domain::query()
            .filter(
                Domain::domain.eq(domain)
                    & Domain::verified_at.is_not_null()
                    & Domain::auto_join_role.is_not_null(),
            )
            .first()
    })
    .await?;
    let Some(found) = found else {
        return Ok(None);
    };
    let organization = central(|| {
        Organization::query()
            .filter(Organization::id.eq(found.organization_id) & Organization::deleted_at.is_null())
            .first()
    })
    .await?;
    Ok(organization
        .filter(|organization| !organization.suspended())
        .map(|organization| (found, organization)))
}

/// Makes the user a member by their address's domain, checked against the plan's seats.
pub(crate) async fn join(
    organization: &Organization,
    user_id: i64,
    domain: Option<String>,
) -> laravel::Result<Member> {
    let refused = || Error::CannotJoin {
        organization: organization.name.clone(),
    };
    let Some(domain) = domain else {
        return Err(Error::EmailNotVerified.into());
    };
    let (rule, found) = joinable(&domain).await?.ok_or_else(refused)?;
    if found.id != organization.id {
        return Err(refused().into());
    }
    let role = rule.auto_join_role.ok_or_else(refused)?;
    let row = service_provider::one_join_at_a_time(organization, || async {
        if membership::role_of(organization, user_id).await?.is_some() {
            return Err(Error::AlreadyAMember {
                organization: organization.name.clone(),
            }
            .into());
        }
        service_provider::check_seats(organization, 1).await?;
        membership::join(organization, user_id, role).await
    })
    .await?;
    MemberJoined {
        organization: organization.clone(),
        user_id,
        role,
        invitation: None,
    }
    .dispatch()
    .await?;
    Ok(Member {
        user_id,
        role,
        inherited: false,
        joined_at: row.created_at,
    })
}

/// Joins a user whose address was just verified to the organization that takes their domain at
/// sign-up. A full plan, or a membership already, skips it.
pub(crate) async fn at_signup<U: HasOrganizations>(user: &U) -> laravel::Result<()> {
    let Some(domain) = verified_domain(user) else {
        return Ok(());
    };
    let Some((rule, organization)) = joinable(&domain).await? else {
        return Ok(());
    };
    if !rule.auto_join_at_signup {
        return Ok(());
    }
    match join(&organization, user.user_id(), Some(domain)).await {
        Ok(_) => Ok(()),
        Err(error) => match error.downcast_ref::<Error>() {
            Some(Error::SeatLimitReached { .. } | Error::AlreadyAMember { .. }) => {
                tracing::info!(%error, "a user didn't join by their email domain");
                Ok(())
            }
            _ => Err(error),
        },
    }
}
