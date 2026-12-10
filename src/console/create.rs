use laravel::console::{Console, clap};

use crate::Organization;
use crate::service_provider::user_by_email;

/// Create an organization.
#[derive(clap::Parser)]
#[command(name = "organization:create")]
pub(crate) struct CreateOrganization {
    /// The organization's name.
    name: String,
    /// The owner's email address.
    #[arg(long)]
    owner: String,
    /// Its slug, lowercase letters, digits and dashes, made from the name by default.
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
