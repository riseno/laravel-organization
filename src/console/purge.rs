use laravel::console::{Console, clap};
use laravel::time::ToSpan;

use crate::{Organization, OrganizationConfig};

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
