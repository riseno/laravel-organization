use laravel::console::{Console, clap};

use crate::models::membership::Membership;
use crate::service_provider::tenancy;
use crate::{Organization, Tenant};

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
