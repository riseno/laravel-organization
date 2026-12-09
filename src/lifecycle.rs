use futures_util::future::BoxFuture;
use laravel::model::update;
use laravel::time::Timestamp;
use serde_json::{Map, Value};

use crate::membership::Membership;
use crate::scope::{Level, ScopedTable};
use crate::{
    Invitation, Organization, OrganizationConfig, OrganizationExported, OrganizationPurged,
    OrganizationSuspended, OrganizationUnsuspended, Project, without_organization_scope,
};

impl Organization {
    /// Suspends the organization: [`IdentifyOrganization`](crate::IdentifyOrganization) refuses
    /// its requests with a `403` page that says so, until it's
    /// [unsuspended](Self::unsuspend). Its data stays as it is.
    ///
    /// ```no_run
    /// # async fn example(mut acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.suspend().await?;
    /// # Ok(()) }
    /// ```
    pub async fn suspend(&mut self) -> laravel::Result<()> {
        update!(self {
            suspended_at: laravel::now()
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
        update!(self {
            suspended_at: None::<Timestamp>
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

    /// Deletes the organization for good, with its members, invitations, projects and every
    /// scoped model's rows, as the daily `organization:purge` does once a
    /// [trashed](Self::trash) organization's grace period is over.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.purge().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// The scoped tables don't need `cascade_on_delete`: their rows go first, project models'
    /// before the projects, and a table whose rows another's foreign key holds up again after it.
    ///
    /// # Errors
    ///
    /// The first error that isn't a foreign key's, or the one that still stops a table after the
    /// others went. What was deleted stays deleted, and purging again picks up the rest.
    pub async fn purge(self) -> laravel::Result<()> {
        without_organization_scope(async {
            let mut tables = scoped_tables();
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
        })
        .await?;
        OrganizationPurged { organization: self }.dispatch().await
    }

    /// Every row of the organization as JSON, keyed by table: the organization, its memberships
    /// and invitations, and each scoped model's rows, as the model serializes them. Await it, or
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

/// The scoped models' tables that exist: projects' and project models' only with projects on.
fn scoped_tables() -> Vec<&'static ScopedTable> {
    let projects = laravel::config().section::<OrganizationConfig>().projects;
    inventory::iter::<ScopedTable>
        .into_iter()
        .filter(|table| {
            projects
                || (table.level == Level::Organization
                    && table.table != <Project as laravel::model::Model>::META.table)
        })
        .collect()
}

/// An organization's export, which [`Organization::export`] starts. Await it for the JSON;
/// [`store`](Self::store) and [`disk`](Self::disk) write it to a file too.
///
/// ```no_run
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// acme.export().disk("s3").await?; // at exports/acme.json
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

    /// Writes the export to this disk, at `exports/{slug}.json` unless [`store`](Self::store)
    /// names the path.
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

    // ponytail: the whole export is built in memory; write a table at a time if organizations
    // grow past that.
    async fn run(self) -> laravel::Result<Value> {
        let Self {
            organization,
            path,
            disk,
        } = self;
        let id = organization.id;
        let mut export = Map::new();
        export.insert("organization".into(), serde_json::to_value(&organization)?);
        let memberships = Membership::query()
            .filter(Membership::organization_id.eq(id))
            .order_by(Membership::id)
            .get()
            .await?;
        export.insert("memberships".into(), serde_json::to_value(memberships)?);
        let invitations = organization
            .invitations()
            .order_by(Invitation::id)
            .get()
            .await?;
        export.insert("invitations".into(), serde_json::to_value(invitations)?);
        without_organization_scope(async {
            for table in scoped_tables() {
                export.insert(table.table.into(), (table.export)(id).await?);
            }
            Ok::<_, laravel::Error>(())
        })
        .await?;
        let export = Value::Object(export);

        let path = match (path, &disk) {
            (Some(path), _) => Some(path),
            (None, Some(_)) => Some(format!("exports/{}.json", organization.slug)),
            (None, None) => None,
        };
        if let Some(path) = &path {
            let contents = serde_json::to_vec_pretty(&export)?;
            match &disk {
                Some(disk) => laravel::storage::disk(disk)?.put(path, contents).await?,
                None => laravel::storage::put(path, contents).await?,
            }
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

impl IntoFuture for Export {
    type Output = laravel::Result<Value>;
    type IntoFuture = BoxFuture<'static, laravel::Result<Value>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}
