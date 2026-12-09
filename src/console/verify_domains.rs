use laravel::console::{Console, clap};

/// Check every custom domain's TXT record again: verify the ones that have it, and unverify the
/// ones that lost it.
#[derive(clap::Parser)]
#[command(name = "organization:verify-domains")]
pub(crate) struct VerifyDomains;

#[laravel::console::command]
impl VerifyDomains {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let (verified, failed) = crate::models::domains::verify_all().await?;
        console.info(format!("{verified} domains are verified."));
        if failed > 0 {
            console.warn(format!(
                "{failed} couldn't be checked and stay as they were; the log has why."
            ));
        }
        Ok(())
    }
}
