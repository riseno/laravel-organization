use laravel::console::{Console, clap};
use laravel::db;

use crate::Organization;

/// Give each organization made before laravel-organization 0.4 its key.
#[derive(clap::Parser)]
#[command(name = "organization:keys")]
pub(crate) struct MakeKeys;

#[laravel::console::command]
impl MakeKeys {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let keys = || db::table("organization_keys").count();
        let before = keys().await?;
        // Outside a transaction, so no rollback takes a key that requests then encrypt with...
        for organization in Organization::query()
            .order_by(Organization::id)
            .get()
            .await?
        {
            organization.encrypter().await?;
        }
        match keys().await? - before {
            0 => console.info("Every organization has its key."),
            1 => console.info("Made 1 key."),
            made => console.info(format!("Made {made} keys.")),
        }
        Ok(())
    }
}
