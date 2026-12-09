use laravel::db::{self, Transaction};

/// Custom domains, each verified by a TXT record. The `organizations.domain` column they replace
/// goes, its values kept as domains to verify, since nothing checked them.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("organization_domains", |table| {
            table.id();
            table
                .foreign_id("organization_id")
                .constrained()
                .cascade_on_delete();
            table.string("domain");
            table.string("token").length(64);
            table.timestamp("verified_at").nullable();
            table.timestamp("checked_at").nullable();
            table.timestamps();

            table.unique(["organization_id", "domain"]);
            table.index(["domain", "verified_at"]);
        })
        .await?;

    let rows = db::query!(tx, "SELECT id, domain FROM organizations WHERE domain IS NOT NULL")
        .select()
        .await?;
    let now = laravel::now().timestamp();
    for row in rows {
        let (id, domain): (i64, String) = (row.try_get("id")?, row.try_get("domain")?);
        let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
        let token = laravel::str::random(32).to_lowercase();
        db::query!(
            tx,
            "INSERT INTO organization_domains (organization_id, domain, token, created_at, updated_at) VALUES ({id}, {domain}, {token}, {now}, {now})"
        )
        .insert()
        .await?;
    }

    tx.schema()
        .alter("organizations", |table| {
            table.drop_unique(["domain"]);
            table.drop_column("domain");
        })
        .await
}
