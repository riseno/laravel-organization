use std::marker::PhantomData;

use futures_util::future::BoxFuture;
use futures_util::stream;
use laravel::config::features::Store;
use laravel::db::col;
use laravel::feature::HasFeatures;
use laravel::http::Download;
use laravel::model::{Column, Model, update};
use laravel::storage::{ByteStream, Bytes};
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::http::current;
use crate::models::membership::Membership;
use crate::scoping::organization_tables::OrganizationTable;
use crate::scoping::scope::{Level, ScopedTable, own_databases};
use crate::tenancy::encryption::encrypter_of;
use crate::tenancy::{sealed, storage, zip};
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
    /// table, as the model serializes them. Await it, or write it to a file, as
    /// [`store`](Export::store) and [`disk`](Export::disk) do, and await the [`ExportFile`]:
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let export = acme.export().await?;
    /// let invoices = &export["invoices"];
    ///
    /// let file = acme.export().disk("s3").await?; // at file.path
    /// # Ok(()) }
    /// ```
    ///
    /// A column the application encrypted with the organization's
    /// [`encrypter`](Self::encrypter) is exported as it's stored, unless
    /// [`decrypting`](Export::decrypting) names it.
    pub fn export(&self) -> Export {
        Export {
            organization: self.clone(),
            path: None,
            disk: None,
            files: false,
            encrypted: false,
            decrypting: Vec::new(),
            output: PhantomData,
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
    central(|| async {
        let connection = match &features.connection {
            Some(name) => laravel::db::connection(name)?,
            None => laravel::db::default_connection()?,
        };
        // An application that uses no flags may not have their table, and then has none to delete...
        if !connection
            .schema()
            .has_table(features.table.as_str())
            .await?
        {
            return Ok(());
        }
        laravel::db::table(features.table.as_str())
            .when_some(
                features.connection.clone(),
                laravel::db::Builder::connection,
            )
            .filter(col("scope").is_in(scopes))
            .delete()
            .await
            .map(drop)
    })
    .await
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

/// An organization's export, which [`Organization::export`] starts. Await it for the JSON; once
/// [`store`](Self::store), [`disk`](Self::disk), [`with_files`](Self::with_files) or
/// [`encrypted`](Self::encrypted) writes it to a file, await it for the [`ExportFile`].
///
/// ```no_run
/// use laravel::time::ToSpan;
///
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let file = acme.export().disk("s3").await?; // at organizations/{id}/exports/{random}.json
/// let url = file.temporary_url(24.hours()).await?;
/// # Ok(()) }
/// ```
#[must_use = "an export does nothing until you await it"]
pub struct Export<Output = Value> {
    organization: Organization,
    path: Option<String>,
    disk: Option<String>,
    files: bool,
    encrypted: bool,
    /// The columns to decrypt, as `(table, column)`.
    decrypting: Vec<(&'static str, &'static str)>,
    output: PhantomData<fn() -> Output>,
}

impl<Output> Export<Output> {
    /// Writes the export to `path`, on the default disk unless [`disk`](Self::disk) names
    /// another.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let file = acme.export().store("exports/acme.json").await?;
    /// # Ok(()) }
    /// ```
    pub fn store(self, path: impl Into<String>) -> Export<ExportFile> {
        let mut export = self.into_file();
        export.path = Some(path.into());
        export
    }

    /// Writes the export to this disk, among the organization's files, at
    /// `organizations/{id}/exports/{random}.json`, unless [`store`](Self::store) names the path:
    /// a purge deletes it with the files on the default disk, and no other export is written
    /// there, so a URL signed for it never serves another.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let file = acme.export().disk("s3").await?;
    /// # Ok(()) }
    /// ```
    pub fn disk(self, disk: impl Into<String>) -> Export<ExportFile> {
        let mut export = self.into_file();
        export.disk = Some(disk.into());
        export
    }

    /// A zip of the export's JSON, as `export.json`, and the organization's files on the default
    /// disk, under `files/`, but for its earlier exports, written among its files, at
    /// `organizations/{id}/exports/{random}.zip`, on the export's disk, the default one unless
    /// [`disk`](Self::disk) names another, or at the path [`store`](Self::store) names. Await it
    /// for the [`ExportFile`], whose [`temporary_url`](ExportFile::temporary_url) downloads it:
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let zip = acme.export().with_files().disk("s3").await?;
    /// let url = zip.temporary_url(24.hours()).await?; // a signed download, for a day
    /// # Ok(()) }
    /// ```
    ///
    /// The files go in a chunk at a time, those that
    /// [`storage().encrypted()`](crate::OrganizationStorage::encrypted) wrote decrypted with the
    /// organization's key, so its owner can read them, and the rest as they're stored, so one the
    /// application encrypted itself is encrypted in the zip too. A sealed file that doesn't
    /// decrypt, as one changed since, fails the export. A zip past 4 GiB or 65,535 files fails,
    /// as it has no ZIP64.
    pub fn with_files(self) -> Export<ExportFile> {
        let mut export = self.into_file();
        export.files = true;
        export
    }

    /// Encrypts the file the export writes, its JSON or its zip, with the organization's
    /// [key](Organization::encrypter), as
    /// [`storage().encrypted()`](crate::OrganizationStorage::encrypted) does a file, a chunk at a
    /// time as it's written, so its plaintext is never on the disk. Await it for the
    /// [`ExportFile`], whose [`download`](ExportFile::download) decrypts it as it's sent:
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let zip = acme.export().with_files().encrypted().disk("s3").await?;
    /// let download = zip.download().await?; // the response, in the request that downloads it
    /// # Ok(()) }
    /// ```
    ///
    /// It decrypts only at the path it was written to, for its organization, as an encrypted file
    /// does, and fails changed by a byte or cut short; among the organization's files,
    /// `storage().encrypted().get(..)` reads it too.
    pub fn encrypted(self) -> Export<ExportFile> {
        let mut export = self.into_file();
        export.encrypted = true;
        export
    }

    /// Decrypts `column`, which the application encrypted with the organization's
    /// [`encrypter`](Organization::encrypter), in the export, the zip's `export.json` too, so its
    /// owner can read it; call it once for each such column.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[laravel_organization::belongs_to_organization]
    /// # #[model]
    /// # pub struct Note { pub id: i64, pub organization_id: i64, pub body: String }
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let zip = acme.export().decrypting(Note::body).with_files().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// The export fails when a value of the column doesn't decrypt with the key, as one stored
    /// before the application encrypted the column.
    pub fn decrypting<M: Model, T>(mut self, column: Column<M, T>) -> Self {
        self.decrypting.push((M::META.table, column.name()));
        self
    }

    fn into_file(self) -> Export<ExportFile> {
        Export {
            organization: self.organization,
            path: self.path,
            disk: self.disk,
            files: self.files,
            encrypted: self.encrypted,
            decrypting: self.decrypting,
            output: PhantomData,
        }
    }
}

impl Export {
    async fn json(self) -> laravel::Result<Value> {
        let export = rows(&self.organization, &self.decrypting).await?;
        OrganizationExported {
            organization: self.organization,
            disk: None,
            path: None,
        }
        .dispatch()
        .await?;
        Ok(export)
    }
}

impl Export<ExportFile> {
    async fn write(self) -> laravel::Result<ExportFile> {
        let Self {
            organization,
            path,
            disk,
            files,
            encrypted,
            decrypting,
            ..
        } = self;
        let extension = if files { "zip" } else { "json" };
        let path = path.unwrap_or_else(|| new_export_path(&organization, extension));
        let target = storage::disk(disk.as_deref())?;
        let json = serde_json::to_vec_pretty(&rows(&organization, &decrypting).await?)?;
        let mut contents: ByteStream = if files {
            let own = organization.storage();
            let source = storage::disk(None)?;
            // Files `storage().encrypted()` sealed go in decrypted, so the zip is its owner's...
            let encrypter = organization.encrypter().await?;
            let mut entries = vec![("export.json".to_owned(), zip::Source::Bytes(json))];
            for file in own.all_files("").await? {
                let stored = own.path(&file);
                // Its earlier exports, and an earlier zip at this path, don't go in this one...
                if file.starts_with(&format!("{EXPORTS}/")) || disk.is_none() && stored == path {
                    continue;
                }
                let (source, encrypter, id) = (source.clone(), encrypter.clone(), organization.id);
                let name = format!("files/{file}");
                let open = async move {
                    let stored = source.read_stream(&stored).await?.stream;
                    sealed::readable(stored, &encrypter, id, &file).await
                };
                entries.push((name, zip::Source::File(Box::pin(open))));
            }
            Box::pin(zip::stream(entries))
        } else {
            Box::pin(stream::once(async { Ok(Bytes::from(json)) }))
        };
        if encrypted {
            let encrypter = organization.encrypter().await?;
            let bound = sealed::bound_on_disk(organization.id, &path);
            contents = Box::pin(sealed::seal(&encrypter, organization.id, &bound, contents)?);
        }
        target.write_stream(&path, contents).await?;
        OrganizationExported {
            organization: organization.clone(),
            disk: disk.clone(),
            path: Some(path.clone()),
        }
        .dispatch()
        .await?;
        Ok(ExportFile {
            disk,
            path,
            name: format!("{}.{extension}", organization.slug),
            organization: organization.id,
            encrypted,
        })
    }
}

impl IntoFuture for Export {
    type Output = laravel::Result<Value>;
    type IntoFuture = BoxFuture<'static, laravel::Result<Value>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.json())
    }
}

impl IntoFuture for Export<ExportFile> {
    type Output = laravel::Result<ExportFile>;
    type IntoFuture = BoxFuture<'static, laravel::Result<ExportFile>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.write())
    }
}

/// The file an export wrote, its JSON or its zip: where it is, and a download of it, signed or
/// sent by the application. Keep it, as JSON, to download the file in a later request, but never
/// take one from a request, whose path could name any file on the disk.
///
/// ```no_run
/// use laravel::time::ToSpan;
///
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let zip = acme.export().with_files().await?;
/// let url = zip.temporary_url(24.hours()).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ExportFile {
    /// The disk it's on, or `None` for the default disk.
    pub disk: Option<String>,
    /// Its path on the disk, as `organizations/42/exports/{random}.zip`.
    pub path: String,
    name: String,
    organization: i64,
    encrypted: bool,
}

impl ExportFile {
    /// A URL that downloads the file, as `acme.zip` or `acme.json`, until `expiration`, a time or
    /// a span from now, as `24.hours()`: the disk's own signed URL, a presigned one on S3 or R2,
    /// or on a local disk with a mount the application signs and serves.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example(file: laravel_organization::ExportFile) -> laravel::Result<()> {
    /// let url = file.temporary_url(24.hours()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// For an [encrypted](Export::encrypted) export, whose URL would download what its owner
    /// can't open: send it with [`download`](Self::download). And the disk's, as a local disk
    /// without a mount, which has no URLs.
    pub async fn temporary_url(
        &self,
        expiration: impl Into<laravel::time::Moment>,
    ) -> laravel::Result<String> {
        if self.encrypted {
            return Err(laravel::abort_with(
                500,
                "This export is encrypted, so a URL would download what its owner can't open: answer the request with `file.download().await`, which decrypts it as it's sent.",
            ));
        }
        let content_type = if self.name.ends_with(".zip") {
            "application/zip"
        } else {
            "application/json"
        };
        storage::disk(self.disk.as_deref())?
            .download(&self.path)?
            .name(self.name.as_str())
            .content_type(content_type)
            .temporary_url(expiration)
            .await
    }

    /// The file as a download, named `acme.zip` or `acme.json`, read from the disk and sent a
    /// chunk at a time, and decrypted as it's sent when the export is
    /// [encrypted](Export::encrypted): neither the file nor its plaintext is ever whole in memory,
    /// which holds a few chunks of 64 KiB for each download, nor is the plaintext written
    /// anywhere, so a zip up to its 4 GiB downloads as a small one does.
    ///
    /// ```no_run
    /// use laravel::http::Download;
    ///
    /// async fn download(file: laravel_organization::ExportFile) -> laravel::Result<Download> {
    ///     file.download().await
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// A `403` while another organization is current, as in its request, so a route that found
    /// another organization's export doesn't send it. The disk's, as a missing file. For an
    /// encrypted export, [`Organization::encrypter`]'s, and a file that doesn't decrypt for its
    /// organization at its path, as one changed since, its first chunk checked before the response
    /// starts; a chunk further on that doesn't decrypt ends the response early, which the browser
    /// marks as a failed download.
    pub async fn download(&self) -> laravel::Result<Download> {
        if current::organization().is_some_and(|current| current.id != self.organization) {
            return Err(laravel::abort_with(
                403,
                "This export is another organization's, so it can't be downloaded here.",
            ));
        }
        let mut file = storage::disk(self.disk.as_deref())?
            .read_stream(&self.path)
            .await?
            .stream;
        if self.encrypted {
            let encrypter = encrypter_of(self.organization).await?;
            let bound = sealed::bound_on_disk(self.organization, &self.path);
            file = sealed::decrypted(file, &encrypter, self.organization, &bound).await?;
        }
        Ok(Download::try_stream(self.name.as_str(), file))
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

/// Every row of the organization as JSON, keyed by table.
// ponytail: the whole export is built in memory; write a table at a time if organizations grow
// past that.
async fn rows(
    organization: &Organization,
    decrypting: &[(&'static str, &'static str)],
) -> laravel::Result<Value> {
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
    // The scoped models' rows, as the organization for row-level security, on its own database
    // when it has one, after the central one's, where the projects are...
    let own = own_databases();
    if own {
        central(|| export_scoped(id, &mut export)).await?;
    }
    isolation::within(organization, async {
        crate::rls::within(id, export_scoped(id, &mut export)).await?;
        if own {
            export_organization_tables(&mut export).await?;
        }
        Ok::<_, laravel::Error>(())
    })
    .await?;
    decrypt(organization, &mut export, decrypting).await?;
    Ok(Value::Object(export))
}

/// Decrypts each of `columns`, as `(table, column)`, in the export's rows, with the organization's
/// key.
async fn decrypt(
    organization: &Organization,
    export: &mut Map<String, Value>,
    columns: &[(&'static str, &'static str)],
) -> laravel::Result<()> {
    if columns.is_empty() {
        return Ok(());
    }
    let encrypter = organization.encrypter().await?;
    for (table, column) in columns {
        let rows = export.get_mut(*table).and_then(Value::as_array_mut);
        for row in rows.into_iter().flatten() {
            if let Some(Value::String(value)) = row.get_mut(*column) {
                *value = encrypter.decrypt_string(value).map_err(|_| {
                    laravel::abort_with(
                        500,
                        format!(
                            "A value of `{table}.{column}` doesn't decrypt with the organization's key, which `decrypting` is for: encrypt every value of the column with `organization.encrypter()`, or leave it out of `decrypting`."
                        ),
                    )
                })?;
            }
        }
    }
    Ok(())
}
