use std::collections::HashSet;

use laravel::db::{self, Transaction};

/// A verified domain's name again, in a unique column that's `NULL` while unverified, so only one
/// organization can have a domain verified, even when two verify it at the same moment. A domain
/// verified for several organizations already stays the first's.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("organization_domains", |table| {
            table.string("verified_domain").nullable();
        })
        .await?;

    let rows = db::query!(
        tx,
        "SELECT id, domain FROM organization_domains WHERE verified_at IS NOT NULL ORDER BY id"
    )
    .select()
    .await?;
    let mut kept = HashSet::new();
    for row in rows {
        let (id, domain): (i64, String) = (row.try_get("id")?, row.try_get("domain")?);
        if kept.insert(domain) {
            db::query!(
                tx,
                "UPDATE organization_domains SET verified_domain = domain WHERE id = {id}"
            )
            .update()
            .await?;
        } else {
            db::query!(
                tx,
                "UPDATE organization_domains SET verified_at = NULL WHERE id = {id}"
            )
            .update()
            .await?;
        }
    }

    tx.schema()
        .alter("organization_domains", |table| {
            table.unique(["verified_domain"]);
        })
        .await
}
