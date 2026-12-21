use futures_util::future::BoxFuture;
use laravel::config::features::Store;
use laravel::db::col;
use laravel::feature::HasFeatures;
use laravel::model::update;
use laravel::storage::Disk;
use laravel::time::Timestamp;
use serde_json::{Map, Value};

use crate::models::membership::Membership;
use crate::scoping::organization_tables::OrganizationTable;
use crate::scoping::scope::{Level, ScopedTable, own_databases};
use crate::tenancy::zip;
use crate::{
    Audit, Domain, Invitation, Organization, OrganizationConfig, OrganizationExported,
    OrganizationPurged, OrganizationSuspended, OrganizationUnsuspended, Project, central,
    scoping::isolation, service_provider, without_organization_scope,
};

impl Organization {
    /// Suspends the organization: [`IdentifyOrganization`](struct@crate::IdentifyOrganization) refuses
    /// its requests with a `403` page that says so, until it's
    /// [unsuspended](Self::unsuspend). Its data stays as it is.
    ///
    /// ```no_run
    /// # async fn example(mut acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.suspend().await?;
    /// # Ok(()) }
    /// ```
    pub async fn suspend(&mut self) -> laravel::Result<()> {
        central(|| {
            update!(self {
                suspended_at: laravel::now()
            })
        })
        .await?;
        OrganizationSuspended {
            organization: self.clone(),
        }
        .dispatch()
        .await
    }

    /// Lifts a [suspension](Self::suspend).
    ///
    /// ```no_run
    /// # async fn example(mut acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.unsuspend().await?;
    /// # Ok(()) }
    /// ```
    pub async fn unsuspend(&mut self) -> laravel::Result<()> {
        central(|| {
            update!(self {
                suspended_at: None::<Timestamp>
            })
        })
        .await?;
        OrganizationUnsuspended {
            organization: self.clone(),
        }
        .dispatch()
        .await
    }

    /// Whether the organization is suspended.
    ///
    /// ```no_run
    /// # fn example(acme: laravel_organization::Organization) {
    /// assert!(!acme.suspended());
    /// # }
    /// ```
    #[must_use]
    pub fn suspended(&self) -> bool {
        self.suspended_at.is_some()
    }

    /// Deletes the organization for good, with its [key](Self::encrypter), members, invitations,
    /// projects and every scoped model's rows, its files on the default disk and, with the
    /// `database` feature store, its and its projects' feature flag values, as the daily
    /// `organization:purge` does once a [trashed](Self::trash) organization's grace period is
    /// over.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.purge().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// The scoped tables don't need `cascade_on_delete`: their rows go first, project models'
    /// before the projects, and a table whose rows another's foreign key holds up again after it.
    /// Files on other disks are the application's to delete, in an
    /// [`OrganizationPurged`](crate::OrganizationPurged) listener.
    ///
    /// # Errors
    ///
    /// The first error that isn't a foreign key's, or the one that still stops a table after the
    /// others went. What was deleted stays deleted, and purging again picks up the rest.
    pub async fn purge(self) -> laravel::Result<()> {
        // Before the row goes, so a purge that fails here finds the organization again...
        purge_features(&self).await?;
        self.storage().delete_directory("").await?;
        let isolation = &service_provider::tenancy().await?.isolation;
        if !isolation.scopes_rows() {
            // Its own database has every scoped row...
            isolation.drop_database(&self).await?;
            central(|| self.clone().delete()).await?;
            return OrganizationPurged { organization: self }.dispatch().await;
        }
        // As the organization, so row-level security shows its rows and no one else's...
        let purged = without_organization_scope(async {
            let mut tables = scoped_tables().await?;
            // Rows of a project model point at projects, which are an organization model's...
            tables.sort_by_key(|table| table.level == Level::Organization);
            while !tables.is_empty() {
                let mut held = Vec::new();
                let mut error = None;
                for table in &tables {
                    // In a savepoint, so a foreign key's refusal doesn't end an outer transaction...
                    let purged = laravel::db::transaction(async |_| (table.purge)(self.id).await);
                    match purged.await {
                        Ok(_) => {}
                        Err(failure) if laravel::db::is_foreign_key_violation(&failure) => {
                            held.push(*table);
                            error = Some(failure);
                        }
                        Err(failure) => return Err(failure),
                    }
                }
                if let Some(error) = error.filter(|_| held.len() == tables.len()) {
                    return Err(error);
                }
                tables = held;
            }
            self.clone().delete().await
        });
        crate::rls::within(self.id, purged).await?;
        OrganizationPurged { organization: self }.dispatch().await
    }

    /// Every row of the organization as JSON, keyed by table: the organization, its memberships,
    /// invitations, domains and audit log, each scoped model's rows and, in a database of its own,
    /// every row of each [`#[in_organization_database]`](crate::in_organization_database) model's
    /// table, as the model serializes them. Await it, or
    /// [`store`](Export::store) it on a [`disk`](Export::disk) too:
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let export = acme.export().await?;
    /// let invoices = &export["invoices"];
    ///
    /// acme.export().store("exports/acme.json").disk("s3").await?;
    /// # Ok(()) }
    /// ```
    pub fn export(&self) -> Export {
        Export {
            organization: self.clone(),
            path: None,
            disk: None,
        }
    }
}

/// Deletes the feature flag values of the organization and its projects from the `database`
/// store's table. Other stores keep theirs, under keys no organization has again.
async fn purge_features(organization: &Organization) -> laravel::Result<()> {
    let features = &laravel::config().features;
    if features.store != Store::Database {
        return Ok(());
    }
    let mut scopes = vec![organization.feature_key().as_str().to_owned()];
    if laravel::config().section::<OrganizationConfig>().projects {
        let projects = central(|| {
            Project::query()
                .filter(Project::organization_id.eq(organization.id))
                .get()
        })
        .await?;
        scopes.extend(
            projects
                .iter()
                .map(|project| project.feature_key().as_str().to_owned()),
        );
    }
    central(|| {
        laravel::db::table(features.table.as_str())
            .when_some(
                features.connection.clone(),
                laravel::db::Builder::connection,
            )
            .filter(col("scope").is_in(scopes))
            .delete()
    })
    .await?;
    Ok(())
}

/// The scoped models' tables on the default connection, which is the organization's own when it
/// has a database of its own: without projects, there are none of theirs.
async fn scoped_tables() -> laravel::Result<Vec<&'static ScopedTable>> {
    let connection = laravel::db::default_connection()?;
    let mut tables = Vec::new();
    for table in inventory::iter::<ScopedTable> {
        if connection.schema().has_table(table.table).await? {
            tables.push(table);
        }
    }
    Ok(tables)
}

/// Adds the organization's rows of each scoped model's table on the default connection to
/// `export`.
async fn export_scoped(
    organization_id: i64,
    export: &mut Map<String, Value>,
) -> laravel::Result<()> {
    without_organization_scope(async {
        for table in scoped_tables().await? {
            export.insert(table.table.into(), (table.export)(organization_id).await?);
        }
        Ok(())
    })
    .await
}

/// Adds every row of each `#[in_organization_database]` table on the default connection, the
/// organization's own database, to `export`.
async fn export_organization_tables(export: &mut Map<String, Value>) -> laravel::Result<()> {
    let connection = laravel::db::default_connection()?;
    without_organization_scope(async {
        for table in inventory::iter::<OrganizationTable> {
            if let Some(rows) = table.export
                && connection.schema().has_table(table.table).await?
            {
                export.insert(table.table.into(), rows().await?);
            }
        }
        Ok(())
    })
    .await
}

/// An organization's export, which [`Organization::export`] starts. Await it for the JSON;
/// [`store`](Self::store) and [`disk`](Self::disk) write it to a file too.
///
/// ```no_run
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// acme.export().disk("s3").await?; // at organizations/{id}/exports/{random}.json
/// # Ok(()) }
/// ```
#[must_use = "an export does nothing until you await it"]
pub struct Export {
    organization: Organization,
    path: Option<String>,
    disk: Option<String>,
}

impl Export {
    /// Writes the export to `path`, on the default disk unless [`disk`](Self::disk) names
    /// another.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.export().store("exports/acme.json").await?;
    /// # Ok(()) }
    /// ```
    pub fn store(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Writes the export to this disk, among the organization's files, at
    /// `organizations/{id}/exports/{random}.json`, unless [`store`](Self::store) names the path:
    /// a purge deletes it with the files on the default disk, and no other export is written
    /// there, so a URL signed for it never serves another.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.export().disk("s3").await?;
    /// # Ok(()) }
    /// ```
    pub fn disk(mut self, disk: impl Into<String>) -> Self {
        self.disk = Some(disk.into());
        self
    }

    /// A zip of the export's JSON, as `export.json`, and the organization's files on the default
    /// disk, under `files/`, but for its earlier exports, written among its files, at
    /// `organizations/{id}/exports/{random}.zip`, on the export's disk, the default one unless
    /// [`disk`](Self::disk) names another, or at the path [`store`](Self::store) names. Await it
    /// for the [`ExportArchive`], whose [`temporary_url`](ExportArchive::temporary_url) downloads
    /// it:
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let archive = acme.export().with_files().disk("s3").await?;
    /// let url = archive.temporary_url(24.hours()).await?; // a signed download, for a day
    /// # Ok(()) }
    /// ```
    ///
    /// The files go in as they're stored, a chunk at a time, so one the application encrypted,
    /// as with the organization's [`encrypter`](Organization::encrypter), is encrypted in the
    /// zip too.
    pub fn with_files(self) -> ExportWithFiles {
        ExportWithFiles { export: self }
    }

    async fn run(self) -> laravel::Result<Value> {
        let Self {
            organization,
            path,
            disk,
        } = self;
        let export = rows(&organization).await?;
        let path = match (path, &disk) {
            (Some(path), _) => Some(path),
            (None, Some(_)) => Some(new_export_path(&organization, "json")),
            (None, None) => None,
        };
        if let Some(path) = &path {
            let contents = serde_json::to_vec_pretty(&export)?;
            disk_named(disk.as_deref())?.put(path, contents).await?;
        }
        OrganizationExported {
            organization,
            disk,
            path,
        }
        .dispatch()
        .await?;
        Ok(export)
    }
}

/// The directory of the organization's files that its exports go in.
const EXPORTS: &str = "exports";

/// A new export's path, unless `store` names one: among the organization's files, so a purge
/// deletes it, and named as no other export is, so a URL signed for one never serves another, as a
/// path from the slug would after a rename.
fn new_export_path(organization: &Organization, extension: &str) -> String {
    let name = format!("{EXPORTS}/{}.{extension}", laravel::str::random(40));
    organization.storage().path(&name)
}

/// The disk `name`, or the default one.
fn disk_named(name: Option<&str>) -> laravel::Result<Disk> {
    match name {
        Some(name) => laravel::storage::disk(name),
        None => laravel::storage::default_disk(),
    }
}

/// Every row of the organization as JSON, keyed by table.
// ponytail: the whole export is built in memory; write a table at a time if organizations grow
// past that.
async fn rows(organization: &Organization) -> laravel::Result<Value> {
    let id = organization.id;
    let mut export = Map::new();
    export.insert("organization".into(), serde_json::to_value(organization)?);
    central(|| async {
        let memberships = Membership::query()
            .filter(Membership::organization_id.eq(id))
            .order_by(Membership::id)
            .get()
            .await?;
        export.insert("memberships".into(), serde_json::to_value(memberships)?);
        let invitations = Invitation::query()
            .filter(Invitation::organization_id.eq(id))
            .order_by(Invitation::id)
            .get()
            .await?;
        export.insert("invitations".into(), serde_json::to_value(invitations)?);
        let domains = Domain::query()
            .filter(Domain::organization_id.eq(id))
            .order_by(Domain::id)
            .get()
            .await?;
        export.insert(
            "organization_domains".into(),
            serde_json::to_value(domains)?,
        );
        let audit = Audit::query()
            .filter(Audit::organization_id.eq(id))
            .order_by(Audit::id)
            .get()
            .await?;
        export.insert("organization_audit".into(), serde_json::to_value(audit)?);
        Ok::<_, laravel::Error>(())
    })
    .await?;
    // The projects are central, and the application's scoped models are on the organization's
    // own database, when it has one, read there as the organization for row-level security...
    central(|| export_scoped(id, &mut export)).await?;
    isolation::within(organization, async {
        crate::rls::within(id, export_scoped(id, &mut export)).await?;
        if own_databases() {
            export_organization_tables(&mut export).await?;
        }
        Ok::<_, laravel::Error>(())
    })
    .await?;
    Ok(Value::Object(export))
}

/// An export with the organization's files, as a zip, which [`Export::with_files`] starts. Await
/// it for the [`ExportArchive`].
///
/// ```no_run
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let archive = acme.export().with_files().store("exports/acme-2026-12-21.zip").await?;
/// # Ok(()) }
/// ```
#[must_use = "an export does nothing until you await it"]
pub struct ExportWithFiles {
    export: Export,
}

impl ExportWithFiles {
    /// Writes the zip to `path`, on the default disk unless [`disk`](Self::disk) names another.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.export().with_files().store("exports/acme.zip").await?;
    /// # Ok(()) }
    /// ```
    pub fn store(mut self, path: impl Into<String>) -> Self {
        self.export.path = Some(path.into());
        self
    }

    /// Writes the zip to this disk, at `organizations/{id}/exports/{random}.zip` unless
    /// [`store`](Self::store) names the path.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.export().with_files().disk("s3").await?;
    /// # Ok(()) }
    /// ```
    pub fn disk(mut self, disk: impl Into<String>) -> Self {
        self.export.disk = Some(disk.into());
        self
    }

    async fn run(self) -> laravel::Result<ExportArchive> {
        let Export {
            organization,
            path,
            disk,
        } = self.export;
        let path = path.unwrap_or_else(|| new_export_path(&organization, "zip"));
        let json = serde_json::to_vec_pretty(&rows(&organization).await?)?;
        let files = organization.storage();
        let mut entries = vec![("export.json".to_owned(), zip::Source::Bytes(json))];
        for file in files.all_files("").await? {
            let stored = files.path(&file);
            // Its earlier exports, and an earlier zip at this path, don't go in this one...
            if file.starts_with(&format!("{EXPORTS}/")) || disk.is_none() && stored == path {
                continue;
            }
            entries.push((format!("files/{file}"), zip::Source::File(stored)));
        }
        let archive = zip::stream(laravel::storage::default_disk()?, entries);
        disk_named(disk.as_deref())?
            .write_stream(&path, archive)
            .await?;
        OrganizationExported {
            organization: organization.clone(),
            disk: disk.clone(),
            path: Some(path.clone()),
        }
        .dispatch()
        .await?;
        Ok(ExportArchive {
            disk,
            path,
            name: format!("{}.zip", organization.slug),
        })
    }
}

impl IntoFuture for ExportWithFiles {
    type Output = laravel::Result<ExportArchive>;
    type IntoFuture = BoxFuture<'static, laravel::Result<ExportArchive>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

/// The zip an [`ExportWithFiles`] wrote: where it is, and a signed download of it.
///
/// ```no_run
/// use laravel::time::ToSpan;
///
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let archive = acme.export().with_files().await?;
/// let url = archive.temporary_url(24.hours()).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub struct ExportArchive {
    /// The disk it's on, or `None` for the default disk.
    pub disk: Option<String>,
    /// Its path on the disk, as `organizations/42/exports/{random}.zip`.
    pub path: String,
    name: String,
}

impl ExportArchive {
    /// A URL that downloads the zip, as `acme.zip`, until `expiration`, a time or a span from
    /// now, as `24.hours()`: the disk's own signed URL, a presigned one on S3 or R2, or on a local
    /// disk with a mount the application signs and serves.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example(archive: laravel_organization::ExportArchive) -> laravel::Result<()> {
    /// let url = archive.temporary_url(24.hours()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The disk's, as a local disk without a mount, which has no URLs.
    pub async fn temporary_url(
        &self,
        expiration: impl Into<laravel::time::Moment>,
    ) -> laravel::Result<String> {
        disk_named(self.disk.as_deref())?
            .download(&self.path)?
            .name(self.name.as_str())
            .content_type("application/zip")
            .temporary_url(expiration)
            .await
    }
}

impl IntoFuture for Export {
    type Output = laravel::Result<Value>;
    type IntoFuture = BoxFuture<'static, laravel::Result<Value>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}
