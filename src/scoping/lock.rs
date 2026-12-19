//! One server at a time for each organization's database: its create, migrate and seed.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use laravel::config::database::Source;
use laravel::db::{Connection, Driver};
use sha2::{Digest, Sha256};

use crate::scoping::isolation::sqlite_file;
use crate::{DatabasePerOrganization, Isolation, Organization};

/// Runs `work` while no other server runs it for the organization's database. On PostgreSQL and
/// MySQL, under a lock on the central database named after the organization's, each on a
/// connection of its own that ends with the lock, so a server that dies lets go of it: not the
/// cache's lock, whose database store can deadlock on MySQL when servers take one at once. On
/// SQLite, under a lock on a file beside the organization's, which the server's and the command's
/// processes share. Nothing to take for a shared database, or a SQLite one in memory, which is
/// each connection's own.
pub(crate) async fn one_server_at_a_time<T>(
    isolation: &dyn Isolation,
    organization: &Organization,
    work: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    let Some(connection) = isolation.connection(organization) else {
        return work.await;
    };
    let tenant = laravel::db::manager().configuration(&connection)?;
    match laravel::db::connection(&connection)?.driver() {
        Driver::Sqlite => match sqlite_file(&tenant.source) {
            Some(file) => beside(&file, work).await,
            None => work.await,
        },
        driver => {
            // The database's name, which is the same on every server, where the URL's host or
            // user may not be...
            let database = match &tenant.source {
                Source::Url(url) => url::Url::parse(url)
                    .map(|url| url.path().trim_start_matches('/').to_owned())
                    .unwrap_or(connection),
                _ => connection,
            };
            let server = DatabasePerOrganization::server()?;
            let locked = on_server(&server, driver, &database, work).await;
            server.close().await;
            locked
        }
    }
}

async fn on_server<T>(
    server: &Connection,
    driver: Driver,
    database: &str,
    work: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    // Hashed, as MySQL's lock names end at 64 characters...
    let digest = Sha256::digest(format!("laravel_organization:migrate:{database}"));
    // In a transaction, which keeps the one connection out of the pool, so it isn't closed for
    // being idle while the work runs...
    let mut lock = server.begin().await?;
    if driver == Driver::Postgres {
        let key = i64::from_be_bytes(digest[..8].try_into().expect("8 bytes of 32"));
        lock.query("select pg_advisory_xact_lock($1)")
            .bind(key)
            .statement()
            .await?;
    } else {
        let name = format!("laravel_organization:{}", hex::encode(&digest[..16]));
        let taken: Option<i64> = lock
            .query("select get_lock(?, -1)")
            .bind(name.as_str())
            .scalar()
            .await?;
        if taken != Some(1) {
            return Err(laravel::Error::msg(format!(
                "MySQL didn't give the lock `{name}`, which keeps other servers from migrating the database `{database}` at once: try again."
            )));
        }
    }
    let output = work.await;
    // PostgreSQL's lock ends with the transaction, and MySQL's with the connection, which the
    // caller closes...
    let _ = lock.rollback().await;
    output
}

/// Runs `work` holding the lock file beside the SQLite database `file`.
async fn beside<T>(
    file: &Path,
    work: impl Future<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    let lock = lock_file(file);
    // Waiting for the lock blocks its thread...
    let _held = tokio::task::spawn_blocking(move || {
        if let Some(directory) = lock.parent() {
            std::fs::create_dir_all(directory)?;
        }
        let held = std::fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock)?;
        held.lock()?;
        Ok::<_, std::io::Error>(held)
    })
    .await??;
    work.await
}

/// The lock file beside the SQLite database `file`: `{file}.lock`.
pub(crate) fn lock_file(file: &Path) -> PathBuf {
    let mut lock = OsString::from(file);
    lock.push(".lock");
    lock.into()
}
