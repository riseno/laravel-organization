use std::path::{Path, PathBuf};
use std::sync::Arc;

use laravel::config::database::Source;
use laravel::db::{AssertSqlSafe, Driver, Migrations};
use laravel_database::db::migrations::Migrator;

use crate::{Organization, service_provider};

/// How organizations' data is kept apart.
///
/// [`SharedDatabase`], the default, keeps every organization in the same tables and scopes their
/// rows by `organization_id`. [`DatabasePerOrganization`] gives each organization a database of
/// its own, which its requests and [`execute`](Organization::execute) run on.
///
/// ```no_run
/// use laravel_organization::{Isolation, Organization, SharedDatabase};
///
/// # async fn example(acme: Organization) -> laravel::Result<()> {
/// assert_eq!(SharedDatabase.connection(&acme), None);
/// # Ok(()) }
/// ```
#[async_trait::async_trait]
pub trait Isolation: Send + Sync + 'static {
    /// The connection the organization's queries run on, or `None` for the default connection.
    /// Called inside a request or `execute`, so it registers the connection if it must.
    ///
    /// ```
    /// # use laravel_organization::{Isolation, Organization, SharedDatabase};
    /// # fn example(acme: &Organization) {
    /// assert_eq!(SharedDatabase.connection(acme), None);
    /// # }
    /// ```
    fn connection(&self, organization: &Organization) -> Option<String>;

    /// Whether scoped models' queries must name their tenant, as in a shared database.
    ///
    /// ```
    /// use laravel_organization::{Isolation, SharedDatabase};
    ///
    /// assert!(SharedDatabase.scopes_rows());
    /// ```
    fn scopes_rows(&self) -> bool;

    /// What stops the application from starting, such as a connection it can't make databases
    /// from.
    ///
    /// ```
    /// use laravel_organization::{Isolation, SharedDatabase};
    ///
    /// assert!(SharedDatabase.check().is_ok());
    /// ```
    ///
    /// # Errors
    ///
    /// The reason, for the startup error.
    fn check(&self) -> Result<(), String> {
        Ok(())
    }

    /// Makes the organization's database, unless it has one: when the organization is created,
    /// and by `organization:migrate`.
    ///
    /// # Errors
    ///
    /// The database's.
    async fn create_database(&self, organization: &Organization) -> laravel::Result<()> {
        let _ = organization;
        Ok(())
    }

    /// Runs the organization's pending migrations, and returns how many ran.
    ///
    /// # Errors
    ///
    /// The first migration that fails.
    async fn migrate(&self, organization: &Organization) -> laravel::Result<usize> {
        let _ = organization;
        Ok(0)
    }

    /// Drops the organization's database: when it's purged.
    ///
    /// # Errors
    ///
    /// The database's.
    async fn drop_database(&self, organization: &Organization) -> laravel::Result<()> {
        let _ = organization;
        Ok(())
    }
}

/// Every organization in the same database and tables, with scoped models' rows filtered by
/// their `organization_id` or `project_id`. The default.
///
/// ```
/// use laravel_organization::{Isolation, SharedDatabase};
///
/// assert!(SharedDatabase.scopes_rows());
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct SharedDatabase;

impl Isolation for SharedDatabase {
    fn connection(&self, _organization: &Organization) -> Option<String> {
        None
    }

    fn scopes_rows(&self) -> bool {
        true
    }
}

/// A database for each organization, on the default connection's server: `{database}_{id}`, or a
/// SQLite file beside the default one. It's created and migrated with the organization, dropped
/// when the organization is purged, and registered at runtime as the connection
/// `organization_{id}`, which the organization's requests and
/// [`execute`](Organization::execute) run on.
///
/// ```no_run
/// use laravel_organization::{DatabasePerOrganization, OrganizationServiceProvider};
/// # use laravel::model::model;
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
/// # impl laravel_organization::HasOrganizations for User {}
///
/// // laravel::db::migrations!(fn tenant_migrations = "database/tenant");
/// # laravel::db::migrations!(fn tenant_migrations = "tests/tenant-migrations");
///
/// let provider = OrganizationServiceProvider::<User>::new()
///     .isolation(DatabasePerOrganization::new().migrations(tenant_migrations()));
/// ```
///
/// The organization's database holds the tables of the `migrations` you give it: those of your
/// scoped models. The central database keeps the rest: users, the package's tables (projects,
/// memberships, invitations, domains, the audit log) and the framework's. The package's own
/// queries go there; your code reaches it from an organization's with
/// [`central`](crate::central).
#[derive(Clone)]
pub struct DatabasePerOrganization {
    migrations: Migrations,
    name: Arc<dyn Fn(&Organization) -> String + Send + Sync>,
}

impl Default for DatabasePerOrganization {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for DatabasePerOrganization {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DatabasePerOrganization")
            .finish_non_exhaustive()
    }
}

impl DatabasePerOrganization {
    /// Each organization's database named `{database}_{id}`, after the default connection's.
    ///
    /// ```
    /// let isolation = laravel_organization::DatabasePerOrganization::new();
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self {
            migrations: Migrations::default(),
            name: Arc::new(|organization| {
                format!(
                    "{}_{}",
                    central_database().unwrap_or_default(),
                    organization.id
                )
            }),
        }
    }

    /// The migrations of each organization's database: your scoped models' tables.
    ///
    /// ```no_run
    /// // laravel::db::migrations!(fn tenant_migrations = "database/tenant");
    /// # laravel::db::migrations!(fn tenant_migrations = "tests/tenant-migrations");
    ///
    /// let isolation = laravel_organization::DatabasePerOrganization::new().migrations(tenant_migrations());
    /// ```
    #[must_use]
    pub fn migrations(mut self, migrations: Migrations) -> Self {
        self.migrations.add(migrations);
        self
    }

    /// Names each organization's database yourself, or its SQLite file's stem.
    ///
    /// ```
    /// let isolation = laravel_organization::DatabasePerOrganization::new()
    ///     .database(|organization| format!("tenant_{}", organization.id));
    /// ```
    #[must_use]
    pub fn database(
        mut self,
        name: impl Fn(&Organization) -> String + Send + Sync + 'static,
    ) -> Self {
        self.name = Arc::new(name);
        self
    }

    fn connection_name(organization: &Organization) -> String {
        format!("organization_{}", organization.id)
    }

    /// The default connection's configuration, with the organization's database in its URL.
    fn config(&self, organization: &Organization) -> laravel::Result<(Driver, Source)> {
        let central = laravel::db::manager().configuration(&central_name())?;
        let Source::Url(url) = &central.source else {
            return Err(laravel::Error::msg(UNSUPPORTED));
        };
        let name = (self.name)(organization);
        tenant_url(url, &name).ok_or_else(|| laravel::Error::msg(UNSUPPORTED))
    }

    /// A connection to the central database, outside any test or request transaction, for
    /// statements such as `CREATE DATABASE`.
    fn server() -> laravel::Result<laravel::db::Connection> {
        let manager = laravel::db::manager();
        let mut config = manager.configuration(&central_name())?;
        config.max_connections = 1;
        manager.connect(config)
    }
}

const UNSUPPORTED: &str = "DatabasePerOrganization makes each organization's database from the default connection's URL, as `postgres://..`, `mysql://..` or `sqlite://..`; give the default connection a URL.";

#[async_trait::async_trait]
impl Isolation for DatabasePerOrganization {
    fn connection(&self, organization: &Organization) -> Option<String> {
        let name = Self::connection_name(organization);
        let manager = laravel::db::manager();
        if manager.configuration(&name).is_err() {
            let (_, source) = self
                .config(organization)
                .expect("`check` made sure the default connection has a URL");
            let mut config = manager
                .configuration(&central_name())
                .expect("`check` made sure the default connection is defined");
            config.source = source;
            manager.add_connection(name.clone(), config);
        }
        Some(name)
    }

    fn scopes_rows(&self) -> bool {
        false
    }

    fn check(&self) -> Result<(), String> {
        let central = laravel::db::manager()
            .configuration(&central_name())
            .map_err(|error| error.to_string())?;
        match &central.source {
            Source::Url(url) if tenant_url(url, "check").is_some() => Ok(()),
            _ => Err(UNSUPPORTED.to_owned()),
        }
    }

    async fn create_database(&self, organization: &Organization) -> laravel::Result<()> {
        let (driver, source) = self.config(organization)?;
        let name = (self.name)(organization);
        match driver {
            Driver::Postgres => {
                let server = Self::server()?;
                let exists = !server
                    .query("select 1 from pg_database where datname = $1")
                    .bind(name.as_str())
                    .select()
                    .await?
                    .is_empty();
                if !exists {
                    let sql = format!("create database {}", quote_postgres(&name));
                    server.query(AssertSqlSafe(sql)).statement().await?;
                }
                server.close().await;
            }
            Driver::MySql | Driver::MariaDb => {
                let server = Self::server()?;
                let sql = format!(
                    "create database if not exists `{}`",
                    name.replace('`', "``")
                );
                server.query(AssertSqlSafe(sql)).statement().await?;
                server.close().await;
            }
            // SQLite makes the file on the first connection, which `mode=rwc` allows...
            Driver::Sqlite => {
                if let Some(parent) = sqlite_file(&source).as_deref().and_then(Path::parent) {
                    std::fs::create_dir_all(parent)?;
                }
            }
        }
        Ok(())
    }

    async fn migrate(&self, organization: &Organization) -> laravel::Result<usize> {
        let name = self.connection(organization).unwrap_or_default();
        let manager = laravel::db::manager();
        let mut config = manager.configuration(&name)?;
        // On a connection of its own, outside any transaction a request or a test has open on
        // the organization's, as MySQL's schema changes commit; an in-memory SQLite database is
        // the registered connection's alone...
        let in_memory = matches!(&config.source, Source::Url(url) if url.starts_with("sqlite:") && sqlite_path(url).is_none());
        let connection = if in_memory {
            laravel::db::connection(&name)?
        } else {
            config.max_connections = 1;
            manager.connect(config)?
        };
        let ran = Migrator {
            connection: connection.clone(),
            migrations: &self.migrations,
        }
        .migrate(|_| {})
        .await;
        if !in_memory {
            connection.close().await;
        }
        ran
    }

    async fn drop_database(&self, organization: &Organization) -> laravel::Result<()> {
        let (driver, source) = self.config(organization)?;
        let name = (self.name)(organization);
        laravel::db::manager().remove_connection(&Self::connection_name(organization));
        match driver {
            Driver::Postgres => {
                let server = Self::server()?;
                let sql = format!(
                    "drop database if exists {} with (force)",
                    quote_postgres(&name)
                );
                server.query(AssertSqlSafe(sql)).statement().await?;
                server.close().await;
            }
            Driver::MySql | Driver::MariaDb => {
                let server = Self::server()?;
                let sql = format!("drop database if exists `{}`", name.replace('`', "``"));
                server.query(AssertSqlSafe(sql)).statement().await?;
                server.close().await;
            }
            Driver::Sqlite => {
                if let Some(file) = sqlite_file(&source)
                    && file.exists()
                {
                    std::fs::remove_file(file)?;
                }
            }
        }
        Ok(())
    }
}

/// A database's name, quoted for PostgreSQL.
fn quote_postgres(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The name of the application's own connection, which the package's tables are on whatever an
/// organization's request made the default.
#[doc(hidden)]
pub fn central_name() -> String {
    laravel::config().database.default.clone()
}

/// The central database's name, from the default connection's URL.
fn central_database() -> Option<String> {
    let central = laravel::db::manager().configuration(&central_name()).ok()?;
    let Source::Url(url) = &central.source else {
        return None;
    };
    if let Some(file) = sqlite_path(url) {
        return Some(Path::new(file).file_stem().map_or_else(
            || "database".to_owned(),
            |stem| stem.to_string_lossy().into_owned(),
        ));
    }
    let url = url::Url::parse(url).ok()?;
    Some(url.path().trim_start_matches('/').to_owned()).filter(|name| !name.is_empty())
}

/// The driver and source of the database `name` on the server of `url`: another database for
/// PostgreSQL and MySQL, another file beside SQLite's, and another in-memory database for one in
/// memory.
fn tenant_url(url: &str, name: &str) -> Option<(Driver, Source)> {
    if url.starts_with("sqlite:") {
        let Some(file) = sqlite_path(url) else {
            return Some((Driver::Sqlite, Source::Url(url.to_owned())));
        };
        let query = url.split_once('?').map(|(_, query)| query);
        let file = Path::new(file).with_file_name(format!("{name}.sqlite"));
        let mut tenant = format!("sqlite://{}", file.display());
        tenant.push_str(&format!("?{}", query.unwrap_or("mode=rwc")));
        return Some((Driver::Sqlite, Source::Url(tenant)));
    }
    let mut parsed = url::Url::parse(url).ok()?;
    let driver = match parsed.scheme() {
        "postgres" | "postgresql" => Driver::Postgres,
        "mysql" => Driver::MySql,
        "mariadb" => Driver::MariaDb,
        _ => return None,
    };
    parsed.set_path(&format!("/{name}"));
    Some((driver, Source::Url(parsed.into())))
}

/// The file a SQLite URL names, or `None` for one in memory.
fn sqlite_path(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("sqlite:")?;
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let path = rest.split('?').next().unwrap_or_default();
    (!path.is_empty() && !path.starts_with(":memory:") && !url.contains("mode=memory"))
        .then_some(path)
}

/// The file of a SQLite source, relative to the application's base path.
fn sqlite_file(source: &Source) -> Option<PathBuf> {
    let Source::Url(url) = source else {
        return None;
    };
    let path = Path::new(sqlite_path(url)?);
    Some(if path.is_absolute() {
        path.to_owned()
    } else {
        laravel::config().app.base_path.join(path)
    })
}

/// Runs `work` on the central database, the application's own connection, from code that runs
/// as an organization with a database of its own, such as a request behind
/// `IdentifyOrganization` with [`DatabasePerOrganization`]. Outside an organization, and with a
/// shared database, it just runs it.
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model] pub struct User { pub id: i64 }
/// # async fn example(id: i64) -> laravel::Result<()> {
/// let user = laravel_organization::central(|| User::find(id)).await?;
/// # Ok(()) }
/// ```
///
/// `work` builds its queries once the central database is the default, as
/// [`execute`](Organization::execute)'s does, since a query resolves its connection when it's
/// built.
pub async fn central<F: IntoFuture>(work: impl FnOnce() -> F) -> F::Output {
    // Boxed, since the package nests it deep inside other futures...
    let work = Box::pin(async move { work().await });
    laravel::db::using_connection(central_name(), work).await
}

/// Runs `future` on the organization's connection.
pub(crate) async fn within<F: Future>(organization: &Organization, future: F) -> F::Output {
    let connection = match service_provider::tenancy().await {
        Ok(tenancy) => tenancy.isolation.connection(organization),
        Err(_) => None,
    };
    match connection {
        Some(name) => laravel::db::using_connection(name, future).await,
        None => future.await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url((_, source): (Driver, Source)) -> String {
        match source {
            Source::Url(url) => url,
            _ => unreachable!(),
        }
    }

    #[test]
    fn an_organizations_database_is_on_the_central_ones_server() {
        let postgres = tenant_url(
            "postgres://app:secret@db:5432/acme?sslmode=require",
            "acme_7",
        );
        assert_eq!(
            url(postgres.unwrap()),
            "postgres://app:secret@db:5432/acme_7?sslmode=require"
        );
        let mysql = tenant_url("mysql://root@127.0.0.1/organization", "organization_7");
        assert_eq!(url(mysql.unwrap()), "mysql://root@127.0.0.1/organization_7");
        let sqlite = tenant_url("sqlite://storage/app.sqlite?mode=rwc", "app_7");
        assert_eq!(
            url(sqlite.unwrap()),
            "sqlite://storage/app_7.sqlite?mode=rwc"
        );
        let memory = tenant_url("sqlite::memory:", "x");
        assert_eq!(url(memory.unwrap()), "sqlite::memory:");
        assert!(tenant_url("redis://localhost", "x").is_none());
    }
}
