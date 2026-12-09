use laravel::console::{Console, clap};
use laravel::time::ToSpan;

use crate::membership::Membership;
use crate::service_provider::{tenancy, user_by_email};
use crate::{Organization, OrganizationConfig, Tenant};

/// Create an organization.
#[derive(clap::Parser)]
#[command(name = "organization:create")]
pub(crate) struct CreateOrganization {
    /// The organization's name.
    name: String,
    /// The owner's email address.
    #[arg(long)]
    owner: String,
    /// Its slug, made from the name by default.
    #[arg(long)]
    slug: Option<String>,
    /// Make it the owner's personal organization.
    #[arg(long)]
    personal: bool,
}

#[laravel::console::command]
impl CreateOrganization {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let owner = user_by_email(&self.owner).await?.ok_or_else(|| {
            laravel::abort_with(
                404,
                format!(
                    "No user has the address {}. Create the user first.",
                    self.owner
                ),
            )
        })?;
        let mut create = Organization::create()
            .name(self.name)
            .owner_id(owner)
            .personal(self.personal);
        if let Some(slug) = self.slug {
            create = create.slug(slug);
        }
        let organization = create.await?;
        console.success(format!(
            "Created {} as `{}`, owned by {}.",
            organization.name, organization.slug, self.owner
        ));
        Ok(())
    }
}

/// List the organizations.
#[derive(clap::Parser)]
#[command(name = "organization:list")]
pub(crate) struct ListOrganizations {
    /// Include trashed organizations.
    #[arg(long)]
    trashed: bool,
}

#[laravel::console::command]
impl ListOrganizations {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let organizations = Organization::query()
            .when(!self.trashed, |query| {
                query.filter(Organization::deleted_at.is_null())
            })
            .order_by(Organization::id)
            .get()
            .await?;
        if organizations.is_empty() {
            console.info("No organizations yet. Create one with `organization:create`.");
            return Ok(());
        }
        let users = &tenancy().await?.users;
        let mut rows = Vec::new();
        // ponytail: two queries per organization, fine for a console listing; join if it grows.
        for organization in &organizations {
            let members = Membership::query()
                .filter(
                    Membership::organization_id.eq(organization.id)
                        & Membership::level.eq(Organization::LEVEL),
                )
                .count()
                .await?
                + 1;
            let owner = (users.email_of)(organization.owner_id)
                .await?
                .unwrap_or_else(|| organization.owner_id.to_string());
            let status = if organization.trashed() {
                "trashed"
            } else if organization.suspended() {
                "suspended"
            } else {
                "active"
            };
            rows.push([
                organization.id.to_string(),
                organization.slug.clone(),
                organization.name.clone(),
                owner,
                members.to_string(),
                status.to_owned(),
            ]);
        }
        console.table(["ID", "Slug", "Name", "Owner", "Members", "Status"], rows);
        Ok(())
    }
}

/// Purge the organizations trashed longer ago than `ORGANIZATION_PURGE_AFTER_DAYS`.
#[derive(clap::Parser)]
#[command(name = "organization:purge")]
pub(crate) struct PurgeOrganizations;

#[laravel::console::command]
impl PurgeOrganizations {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let days = laravel::config()
            .section::<OrganizationConfig>()
            .purge_after_days;
        let trashed_before = laravel::now()
            .checked_sub(i64::from(days).days())?
            .timestamp();
        let due = Organization::query()
            .filter(Organization::deleted_at.lt(trashed_before))
            .order_by(Organization::id)
            .get()
            .await?;
        for organization in due {
            let name = format!("{} (`{}`)", organization.name, organization.slug);
            organization.purge().await?;
            console.info(format!("Purged {name}."));
        }
        Ok(())
    }
}

/// Check every custom domain's TXT record again: verify the ones that have it, and unverify the
/// ones that lost it.
#[derive(clap::Parser)]
#[command(name = "organization:verify-domains")]
pub(crate) struct VerifyDomains;

#[laravel::console::command]
impl VerifyDomains {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let (verified, failed) = crate::domains::verify_all().await?;
        console.info(format!("{verified} domains are verified."));
        if failed > 0 {
            console.warn(format!(
                "{failed} couldn't be checked and stay as they were; the log has why."
            ));
        }
        Ok(())
    }
}

/// Create and migrate each organization's own database, with `DatabasePerOrganization`.
#[derive(clap::Parser)]
#[command(name = "organization:migrate")]
pub(crate) struct MigrateOrganizations {
    /// Only the organization with this slug.
    #[arg(long)]
    organization: Option<String>,
}

#[laravel::console::command]
impl MigrateOrganizations {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let isolation = &tenancy().await?.isolation;
        if isolation.scopes_rows() {
            console.info(
                "Organizations share the database, whose `migrate` migrates them. Give each one its own with `DatabasePerOrganization`.",
            );
            return Ok(());
        }
        let organizations = Organization::query()
            .when_some(self.organization.as_deref(), |query, slug| {
                query.filter(Organization::slug.eq(slug))
            })
            .order_by(Organization::id)
            .get()
            .await?;
        if organizations.is_empty() {
            console.info("No organization to migrate.");
        }
        for organization in organizations {
            isolation.create_database(&organization).await?;
            let ran = isolation.migrate(&organization).await?;
            console.info(format!(
                "Migrated {} (`{}`): {ran} migrations.",
                organization.name, organization.slug
            ));
        }
        Ok(())
    }
}
