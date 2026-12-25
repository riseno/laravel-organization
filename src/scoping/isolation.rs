use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use laravel::config::database::{ConnectionConfig, Host, Source};
use laravel::config::{Config, cache, queue, session, workflow};
use laravel::db::{AssertSqlSafe, Connection, DatabaseError, Driver, Migrations};
use laravel::time::ToSpan;
use laravel_database::db::migrations::Migrator;
use laravel_database::db::migrations::refresh::RefreshDatabase;
use laravel_database::db::seeders;

use crate::scoping::lock;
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

    /// Runs the organization's seeder on its database: after a new organization's migrations,
    /// and on every organization's with `organization:migrate --seed`. Nothing by default.
    ///
    /// ```no_run
    /// use laravel_organization::Isolation;
    ///
    /// # async fn example(isolation: &dyn Isolation, acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// isolation.seed(&acme).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The seeder's, after rolling back what it wrote.
    async fn seed(&self, organization: &Organization) -> laravel::Result<()> {
        let _ = organization;
        Ok(())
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

/// A database for each organization, on the default connection's server:
/// `{database}_organization{id}`, or a SQLite file beside the default one. It's created and
/// migrated with the organization, dropped when the organization is purged, and registered at
/// runtime as the connection `organization_{id}`, which the organization's requests and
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
/// [`central`](crate::central). So do the framework's database stores that name no connection:
/// the cache and its locks, the queue, failed jobs, batches, feature flags, workflows and database
/// sessions, which the provider points at the central connection.
///
/// `organization:migrate` brings every organization's database up to date after a deploy, one
/// server at a time for each, so every server may run it at once. Queue workers register every
/// organization's connection when they start and each minute, since they read a job's models
/// again from it before the job's middleware runs. Jobs carry keys all the same: a job with a
/// model of an organization created in the last minute can reach a worker before its tick.
#[derive(Clone)]
pub struct DatabasePerOrganization {
    migrations: Migrations,
    seeder: Option<Arc<dyn Fn() -> BoxFuture<'static, laravel::Result<()>> + Send + Sync>>,
    name: Arc<dyn Fn(&Organization) -> String + Send + Sync>,
    pool: Arc<dyn Fn(ConnectionConfig) -> ConnectionConfig + Send + Sync>,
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
    /// Each organization's database named `{database}_organization{id}`, after the default
    /// connection's, which no copy of it that `refresh_database` gives a test is named.
    ///
    /// ```
    /// let isolation = laravel_organization::DatabasePerOrganization::new();
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self {
            migrations: Migrations::default(),
            seeder: None,
            name: Arc::new(|organization| {
                format!(
                    "{}_organization{}",
                    central_database().unwrap_or_default(),
                    organization.id
                )
            }),
            pool: Arc::new(|pool| pool),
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

    /// The seeder of each organization's database, a `#[seeder]` function: it runs as the
    /// organization, in a transaction on its database, after a new organization's migrations,
    /// and on every organization's with `organization:migrate --seed`, so it must be safe to run
    /// again, as with `first_or_create`.
    ///
    /// ```
    /// use laravel::db::seeder;
    ///
    /// #[seeder]
    /// pub async fn tenant() -> laravel::Result<()> {
    ///     // Category::first_or_create(Category::name.eq("General"), ..).await?;
    ///     Ok(())
    /// }
    ///
    /// let isolation = laravel_organization::DatabasePerOrganization::new().seeder(tenant);
    /// ```
    ///
    /// Each seeder it calls runs once, as in `db:seed`, and `Organization::current()` is the
    /// organization being seeded.
    #[must_use]
    pub fn seeder<F>(mut self, seeder: impl Fn() -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = laravel::Result<()>> + Send + 'static,
    {
        self.seeder = Some(Arc::new(move || Box::pin(seeder())));
        self
    }

    /// Names each organization's database yourself, or its SQLite file's stem, from what never
    /// changes and is never another organization's, as the id: a name from the slug follows a
    /// rename to another database, and gives the old one, rows and all, to the next organization
    /// that takes the slug.
    ///
    /// ```
    /// let isolation = laravel_organization::DatabasePerOrganization::new()
    ///     .database(|organization| format!("tenant_{}", organization.id));
    /// ```
    ///
    /// In a test that refreshes the database, each organization's database is named after the
    /// test's copy of the central one instead, `{copy}_organization{id}`, so tests at once never
    /// share one, and none reaches a database outside the tests.
    #[must_use]
    pub fn database(
        mut self,
        name: impl Fn(&Organization) -> String + Send + Sync + 'static,
    ) -> Self {
        self.name = Arc::new(name);
        self
    }

    /// Sizes each organization's connection pool, on every server. Each starts with 1
    /// connection, closed after 60 seconds unused, whatever the central pool's size, so a server
    /// holds one for each organization it served in the last minute, beside the central pool.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    ///
    /// let isolation = laravel_organization::DatabasePerOrganization::new()
    ///     .pool(|pool| pool.max_connections(3).idle_timeout(5.minutes()));
    /// ```
    ///
    /// Keep `servers × (central pool + each organization's pool × organizations a server serves
    /// at once)` under the database's `max_connections`, 100 by default on PostgreSQL: a server
    /// warns when it starts if it alone could pass it. Once many organizations are active at
    /// once, put PgBouncer in transaction mode between the servers and PostgreSQL.
    #[must_use]
    pub fn pool(
        mut self,
        pool: impl Fn(ConnectionConfig) -> ConnectionConfig + Send + Sync + 'static,
    ) -> Self {
        self.pool = Arc::new(pool);
        self
    }

    fn connection_name(organization: &Organization) -> String {
        format!("organization_{}", organization.id)
    }

    /// The organization's database: [`database`](Self::database)'s name for it, or in a test
    /// that refreshes the database, one after the test's copy.
    fn database_name(&self, organization: &Organization) -> String {
        match test_copy() {
            Some(copy) => format!("{copy}_organization{}", organization.id),
            None => (self.name)(organization),
        }
    }

    /// The organization's connection: the default connection's, on the organization's database,
    /// with a pool of its own.
    fn config(&self, organization: &Organization) -> laravel::Result<(Driver, ConnectionConfig)> {
        let central = laravel::db::manager().configuration(&central_name())?;
        let name = self.database_name(organization);
        let (driver, config) =
            tenant_config(central, &name).ok_or_else(|| laravel::Error::msg(UNSUPPORTED))?;
        Ok((driver, (self.pool)(config)))
    }

    /// A connection to the central database, outside any test or request transaction, for
    /// statements such as `CREATE DATABASE` and the migrations' lock: in a test, to its copy,
    /// as the database the test names may not exist.
    pub(crate) fn server() -> laravel::Result<Connection> {
        let manager = laravel::db::manager();
        let central = manager.configuration(&central_name())?;
        let mut config = match test_copy() {
            Some(copy) => tenant_config(central.clone(), &copy).map_or(central, |(_, copy)| copy),
            None => central,
        };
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
            let (_, config) = self
                .config(organization)
                .expect("`check` made sure the default connection has a URL");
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
        let (driver, ConnectionConfig { source, .. }) = self.config(organization)?;
        let name = self.database_name(organization);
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

    async fn seed(&self, organization: &Organization) -> laravel::Result<()> {
        let Some(seeder) = &self.seeder else {
            return Ok(());
        };
        // As `db:seed` runs one: in a transaction, with each seeder it calls run once...
        organization
            .execute(|| seeders::run(seeder(), BTreeSet::new(), None))
            .await
            .map(drop)
    }

    async fn drop_database(&self, organization: &Organization) -> laravel::Result<()> {
        let (driver, ConnectionConfig { source, .. }) = self.config(organization)?;
        let name = self.database_name(organization);
        laravel::db::manager().remove_connection(&Self::connection_name(organization));
        if driver == Driver::Sqlite {
            if let Some(file) = sqlite_file(&source) {
                // With its lock, and the `-wal` and `-shm` a connection still open leaves...
                let beside = |suffix: &str| {
                    let mut path = file.clone().into_os_string();
                    path.push(suffix);
                    PathBuf::from(path)
                };
                for file in [
                    lock::lock_file(&file),
                    beside("-wal"),
                    beside("-shm"),
                    file.clone(),
                ] {
                    if file.exists() {
                        std::fs::remove_file(file)?;
                    }
                }
            }
            return Ok(());
        }
        let server = Self::server()?;
        let dropped = drop_named(&server, &name).await;
        server.close().await;
        dropped
    }
}

/// Drops the PostgreSQL or MySQL database `name` from `server`. On PostgreSQL, a plain `drop
/// database`, after ending the role's own connections to it, as its pool's: `with (force)` would
/// end every connection, which a role that isn't a superuser may only do with
/// `pg_signal_backend`, and fails on an autovacuum worker's. PostgreSQL ends that one itself, and
/// waits a few seconds for the others; a connection of the role's that opens again meanwhile is
/// ended again, a few times.
async fn drop_named(server: &Connection, name: &str) -> laravel::Result<()> {
    if server.driver() != Driver::Postgres {
        let sql = format!("drop database if exists `{}`", name.replace('`', "``"));
        return server.query(AssertSqlSafe(sql)).statement().await.map(drop);
    }
    let sql = format!("drop database if exists {}", quote_postgres(name));
    let own = "select pg_terminate_backend(pid) from pg_stat_activity \
        where datname = $1 and usename = current_user and pid <> pg_backend_pid()";
    let mut tries = 1;
    loop {
        server.query(own).bind(name).select().await?;
        match server.query(AssertSqlSafe(sql.clone())).statement().await {
            Err(error) if tries < 3 && in_use(&error) => tries += 1,
            dropped => return dropped.map(drop),
        }
        laravel::task::sleep(200.milliseconds()).await;
    }
}

/// Whether `error` is PostgreSQL's refusal to drop a database that a connection is still on.
fn in_use(error: &laravel::Error) -> bool {
    matches!(
        error.downcast_ref::<DatabaseError>(),
        Some(DatabaseError::Database(server)) if server.code.as_deref() == Some("55006")
    )
}

/// Makes the organization's database if it's missing, runs its pending migrations and, with
/// `seed`, its seeder, and returns how many migrations ran: one server at a time for each
/// organization's database, so `organization:migrate` on every server of a deploy, and the
/// listener of a new organization, take turns.
pub(crate) async fn prepare(
    isolation: &dyn Isolation,
    organization: &Organization,
    seed: bool,
) -> laravel::Result<usize> {
    // A `seed_once` seeder's organizations are made before the provider boots...
    find_test_copy().await?;
    let work = Box::pin(async {
        isolation.create_database(organization).await?;
        let ran = isolation.migrate(organization).await?;
        if seed {
            isolation.seed(organization).await?;
        }
        Ok(ran)
    });
    lock::one_server_at_a_time(isolation, organization, work).await
}

/// Registers every organization's connection, as each queue worker's tick does, since a worker
/// reads a job's models again from the connection each was read from, before the job's
/// middleware runs. Registering opens nothing.
pub(crate) async fn register_connections() -> laravel::Result<()> {
    let isolation = &service_provider::tenancy().await?.isolation;
    // ponytail: every organization's row each minute; read those created since the last tick if
    // thousands of them make it slow.
    for organization in Organization::query().get().await? {
        isolation.connection(&organization);
    }
    Ok(())
}

/// What a database for each organization needs when the application boots: in a test that
/// refreshes the database, its copy's name, and the databases earlier tests on the copy left
/// dropped; elsewhere, in the background, a warning when one server could run the database out
/// of connections.
pub(crate) async fn boot(databases: Option<DatabasePerOrganization>) -> laravel::Result<()> {
    match (find_test_copy().await?, databases) {
        (Some(copy), _) => drop_leftovers(&copy).await,
        (None, Some(databases)) => {
            laravel::task::spawn(async move {
                if let Ok(Some(warning)) = pools_warning(&databases).await {
                    tracing::warn!(target: "laravel_organization", "{warning}");
                }
            });
            Ok(())
        }
        (None, None) => Ok(()),
    }
}

/// The name of the copy of the central database that `refresh_database` gave the test, read
/// once, or `None` outside such a test, or with SQLite in memory, which has no copy.
async fn find_test_copy() -> laravel::Result<Option<String>> {
    let tenancy = service_provider::tenancy().await?;
    if let Some(copy) = tenancy.test_copy.get() {
        return Ok(copy.clone());
    }
    let copy = match laravel::resolve::<RefreshDatabase>().await {
        Ok(_) => copy_name().await?,
        Err(_) => None,
    };
    Ok(tenancy.test_copy.get_or_init(|| copy).clone())
}

/// The name of the database the central connection is on, a SQLite file's stem.
async fn copy_name() -> laravel::Result<Option<String>> {
    let central = laravel::db::connection(&central_name())?;
    let name: Option<String> = match central.driver() {
        Driver::Postgres => central.query("select current_database()").scalar().await?,
        Driver::MySql | Driver::MariaDb => central.query("select database()").scalar().await?,
        Driver::Sqlite => {
            let main = "select file from pragma_database_list where name = 'main'";
            let file: Option<String> = central.query(main).scalar().await?;
            file.as_deref()
                .and_then(|file| Path::new(file).file_stem())
                .map(|stem| stem.to_string_lossy().into_owned())
        }
    };
    Ok(name.filter(|name| !name.is_empty()))
}

/// The test's copy that [`find_test_copy`] found.
fn test_copy() -> Option<String> {
    let tenancy =
        laravel_core::container::built::<service_provider::Tenancy>("DatabasePerOrganization");
    tenancy.test_copy.get().cloned().flatten()
}

/// Drops the organizations' databases that earlier tests on the copy left,
/// `{copy}_organization{id}`: their organizations' rows rolled back with them, but their
/// databases, made and migrated outside the test's transaction, stayed. One whose organization
/// the copy has, as a `seed_once` seeder's, stays.
async fn drop_leftovers(copy: &str) -> laravel::Result<()> {
    let kept: BTreeSet<i64> = Organization::query()
        .pluck(Organization::id)
        .await?
        .into_iter()
        .collect();
    let prefix = format!("{copy}_organization");
    let left = |name: &str| {
        name.strip_prefix(&prefix)
            .and_then(|id| id.parse().ok())
            .is_some_and(|id| !kept.contains(&id))
    };
    let central = laravel::db::manager().configuration(&central_name())?;
    if let Some(file) = sqlite_file(&central.source) {
        // Each one's file, its lock, and its `-wal` and `-shm`, beside the central one...
        let directory = file.parent().unwrap_or(Path::new("."));
        for entry in std::fs::read_dir(directory)?.flatten() {
            let file = entry.file_name();
            let file = file.to_string_lossy();
            if file
                .split_once(".sqlite")
                .is_some_and(|(name, _)| left(name))
            {
                std::fs::remove_file(entry.path())?;
            }
        }
        return Ok(());
    }
    let server = DatabasePerOrganization::server()?;
    let list = match server.driver() {
        Driver::Postgres => "select datname::text as name from pg_database where datname like $1",
        _ => "select schema_name as name from information_schema.schemata where schema_name like ?",
    };
    let dropped = async {
        let rows = server
            .query(list)
            .bind(format!("{prefix}%"))
            .select()
            .await?;
        for row in rows.iter() {
            let name: String = row.try_get("name")?;
            if left(&name) {
                drop_named(&server, &name).await?;
            }
        }
        Ok(())
    }
    .await;
    server.close().await;
    dropped
}

/// What one server could open, its central pool and a pool for every organization, all in use
/// at once, when it's more than the database takes, on PostgreSQL and MySQL.
async fn pools_warning(databases: &DatabasePerOrganization) -> laravel::Result<Option<String>> {
    let central = laravel::db::connection(&central_name())?;
    let limit: Option<i64> = match central.driver() {
        Driver::Postgres => {
            let sql = "select current_setting('max_connections')::bigint";
            central.query(sql).scalar().await?
        }
        Driver::MySql | Driver::MariaDb => {
            let sql = "select cast(@@max_connections as signed)";
            central.query(sql).scalar().await?
        }
        Driver::Sqlite => return Ok(None),
    };
    let active = || Organization::query().filter(Organization::deleted_at.is_null());
    let (Some(limit), Some(first)) = (limit, active().first().await?) else {
        return Ok(None);
    };
    let organizations = active().count().await?;
    let each = u64::from(databases.config(&first)?.1.max_connections);
    let own = u64::from(central.configuration().max_connections);
    let most = own + each * organizations;
    Ok((most > limit.unsigned_abs()).then(|| format!(
        "One server could open {most} connections to the database, {own} for the central pool and {each} for each of the {organizations} organizations', and the database takes {limit}. Keep servers × (the central pool + each organization's pool × the organizations a server serves at once) under its `max_connections`: smaller pools with `DatabasePerOrganization::pool(..)` and `DB_MAX_CONNECTIONS`, or PgBouncer in transaction mode in front of PostgreSQL."
    )))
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

/// Points the framework's database stores that name no connection at the central one, the
/// default connection's, since an organization's request makes its own database the default:
/// the cache's (its locks follow it), the queue's, failed jobs', batches', feature flags',
/// workflows' and database sessions'. A connection the environment names stays, and the
/// application's own configuration, which comes after, has the last word.
pub(crate) fn pin_stores(config: &mut Config) {
    let central = config.database.default.clone();
    let pin = |connection: &mut Option<String>| {
        connection.get_or_insert_with(|| central.clone());
    };
    for store in config.cache.stores.values_mut() {
        if let cache::StoreConfig::Database(store) = store {
            pin(&mut store.connection);
        }
    }
    for connection in config.queue.connections.values_mut() {
        if let queue::ConnectionConfig::Database(queue) = connection {
            pin(&mut queue.connection);
        }
    }
    if let queue::FailedJobs::Database(failed) = &mut config.queue.failed {
        pin(&mut failed.connection);
    }
    pin(&mut config.queue.batches.connection);
    pin(&mut config.features.connection);
    for store in config.workflow.stores.values_mut() {
        if let workflow::StoreConfig::Database(store) = store {
            pin(&mut store.connection);
        }
    }
    // A Redis session's connection is a Redis connection's name...
    if config.session.driver == session::Driver::Database {
        pin(&mut config.session.connection);
    }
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

/// The connection to the database `name` beside the central one: its URL's, its readers' and
/// writer's, with a pool of 1 connection closed after a minute unused. A reader or writer given
/// by host keeps the URL's database already; one given by URL names the central database, so it's
/// swapped too, else the organization's reads or writes would go there.
fn tenant_config(central: ConnectionConfig, name: &str) -> Option<(Driver, ConnectionConfig)> {
    let Source::Url(url) = &central.source else {
        return None;
    };
    let (driver, url) = tenant_url(url, name)?;
    let mut config = central.max_connections(1).idle_timeout(60.seconds());
    config.source = Source::Url(url);
    for endpoint in config.read.iter_mut().chain(config.write.iter_mut()) {
        for host in &mut endpoint.hosts {
            if let Host::Url(url) = host {
                *url = tenant_url(url, name)?.1;
            }
        }
    }
    Some((driver, config))
}

/// The driver and URL of the database `name` on the server of `url`: another database for
/// PostgreSQL and MySQL, another file beside SQLite's, and another in-memory database for one in
/// memory.
fn tenant_url(url: &str, name: &str) -> Option<(Driver, String)> {
    if url.starts_with("sqlite:") {
        let Some(file) = sqlite_path(url) else {
            return Some((Driver::Sqlite, url.to_owned()));
        };
        let query = url.split_once('?').map(|(_, query)| query);
        let file = Path::new(file).with_file_name(format!("{name}.sqlite"));
        let mut tenant = format!("sqlite://{}", file.display());
        tenant.push_str(&format!("?{}", query.unwrap_or("mode=rwc")));
        return Some((Driver::Sqlite, tenant));
    }
    let mut parsed = url::Url::parse(url).ok()?;
    let driver = match parsed.scheme() {
        "postgres" | "postgresql" => Driver::Postgres,
        "mysql" => Driver::MySql,
        "mariadb" => Driver::MariaDb,
        _ => return None,
    };
    parsed.set_path(&format!("/{name}"));
    Some((driver, parsed.into()))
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
pub(crate) fn sqlite_file(source: &Source) -> Option<PathBuf> {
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
    use laravel::config::Env;
    use laravel::config::database::Endpoint;
    use laravel::config::queue::DatabaseQueue;

    use super::*;

    fn url(tenant: Option<(Driver, String)>) -> String {
        tenant.unwrap().1
    }

    #[test]
    fn an_organizations_database_is_on_the_central_ones_server() {
        let postgres = tenant_url(
            "postgres://app:secret@db:5432/acme?sslmode=require",
            "acme_7",
        );
        assert_eq!(
            url(postgres),
            "postgres://app:secret@db:5432/acme_7?sslmode=require"
        );
        let mysql = tenant_url("mysql://root@127.0.0.1/organization", "organization_7");
        assert_eq!(url(mysql), "mysql://root@127.0.0.1/organization_7");
        let sqlite = tenant_url("sqlite://storage/app.sqlite?mode=rwc", "app_7");
        assert_eq!(url(sqlite), "sqlite://storage/app_7.sqlite?mode=rwc");
        let memory = tenant_url("sqlite::memory:", "x");
        assert_eq!(url(memory), "sqlite::memory:");
        assert!(tenant_url("redis://localhost", "x").is_none());
    }

    #[test]
    fn an_organizations_pool_is_small_and_its_readers_and_writer_are_its_own() {
        let mut central = ConnectionConfig::new("postgres://app@db/acme").max_connections(20);
        central.read = Some(
            "replica-1,postgres://reader@replica-2/acme"
                .parse()
                .unwrap(),
        );
        central.write = Some(Endpoint::new("postgres://writer@primary/acme"));

        let (driver, tenant) = tenant_config(central, "acme_7").unwrap();

        assert_eq!(driver, Driver::Postgres);
        assert!(matches!(&tenant.source, Source::Url(url) if url == "postgres://app@db/acme_7"));
        assert_eq!(tenant.max_connections, 1);
        assert_eq!(tenant.idle_timeout, Some(60.seconds().into()));
        let hosts = |endpoint: Option<Endpoint>| -> Vec<String> {
            endpoint
                .unwrap()
                .hosts
                .into_iter()
                .map(|host| match host {
                    Host::Address(address) => address,
                    Host::Url(url) => url,
                })
                .collect()
        };
        // A host keeps the URL's database, the organization's; a URL named the central one...
        assert_eq!(
            hosts(tenant.read),
            ["replica-1", "postgres://reader@replica-2/acme_7"]
        );
        assert_eq!(hosts(tenant.write), ["postgres://writer@primary/acme_7"]);
    }

    #[test]
    fn stores_that_name_no_connection_are_pinned_to_the_central_one() {
        let mut config = Config::from_env(&Env::from_iter([
            ("DB_CONNECTION", "central"),
            ("DATABASE_URL", "postgres://app@db/app"),
            ("DB_QUEUE_FAILED_CONNECTION", "audit"),
            ("SESSION_DRIVER", "database"),
        ]));
        config
            .queue
            .connections
            .insert("reports".to_owned(), DatabaseQueue::new().into());

        pin_stores(&mut config);

        let cache::StoreConfig::Database(cache) = &config.cache.stores["database"] else {
            unreachable!()
        };
        assert_eq!(cache.connection.as_deref(), Some("central"));
        assert_eq!(cache.lock_connection, None, "locks follow the store");
        for name in ["database", "reports"] {
            let queue::ConnectionConfig::Database(queue) = &config.queue.connections[name] else {
                unreachable!()
            };
            assert_eq!(queue.connection.as_deref(), Some("central"), "{name}");
        }
        let queue::FailedJobs::Database(failed) = &config.queue.failed else {
            unreachable!()
        };
        assert_eq!(failed.connection.as_deref(), Some("audit"), "set, so kept");
        assert_eq!(config.queue.batches.connection.as_deref(), Some("central"));
        assert_eq!(config.features.connection.as_deref(), Some("central"));
        let workflow::StoreConfig::Database(workflow) = &config.workflow.stores["database"] else {
            unreachable!()
        };
        assert_eq!(workflow.connection.as_deref(), Some("central"));
        assert_eq!(config.session.connection.as_deref(), Some("central"));
    }

    #[test]
    fn a_redis_sessions_connection_is_left_alone() {
        let mut config = Config::from_env(&Env::from_iter([("SESSION_DRIVER", "redis")]));

        pin_stores(&mut config);

        assert_eq!(config.session.connection, None);
    }
}
