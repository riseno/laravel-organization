use laravel::console::{Console, clap};

use crate::Organization;
use crate::service_provider::tenancy;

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
