use std::num::NonZeroUsize;

use futures_util::StreamExt;
use laravel::console::{Console, clap};

use crate::Organization;
use crate::scoping::isolation;
use crate::service_provider::tenancy;

/// Create and migrate each organization's own database, with `DatabasePerOrganization`.
#[derive(clap::Parser)]
#[command(name = "organization:migrate")]
pub(crate) struct MigrateOrganizations {
    /// Only the organization with this slug.
    #[arg(long)]
    organization: Option<String>,
    /// Run each organization's seeder too, after its migrations.
    #[arg(long)]
    seed: bool,
    /// How many organizations to migrate at once.
    #[arg(long, default_value = "1")]
    parallel: NonZeroUsize,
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
        let (seed, total) = (self.seed, organizations.len());
        // In this task, so each keeps the command's context...
        let mut migrating = futures_util::stream::iter(organizations)
            .map(|organization| async move {
                let prepared = isolation::prepare(&**isolation, &organization, seed).await;
                (organization, prepared)
            })
            .buffer_unordered(self.parallel.get());
        let mut failed = Vec::new();
        while let Some((organization, prepared)) = migrating.next().await {
            let named = format!("{} (`{}`)", organization.name, organization.slug);
            match prepared {
                Ok(ran) => {
                    let migrations = if ran == 1 { "migration" } else { "migrations" };
                    let seeded = if seed { ", and seeded" } else { "" };
                    console.info(format!("Migrated {named}: {ran} {migrations}{seeded}."));
                }
                Err(error) => {
                    console.error(format!("{named} failed: {error:#}"));
                    failed.push(named);
                }
            }
        }
        if failed.is_empty() {
            return Ok(());
        }
        Err(laravel::Error::msg(format!(
            "{} of {} organizations failed: {}. Fix what failed, then run `organization:migrate` again.",
            failed.len(),
            total,
            failed.join(", ")
        )))
    }
}
