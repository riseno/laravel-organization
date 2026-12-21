use std::path::PathBuf;

use futures_util::TryStreamExt;
use laravel::config::app::Environment;
use laravel::config::filesystems::DiskConfig;
use laravel::storage::{Bytes, Contents, Disk};

use crate::scoping::scope::Level;
use crate::tenancy::sealed::EncryptedStorage;
use crate::{Organization, http::current};

/// The current organization's files: the default disk's, under `organizations/{id}/`, so paths
/// never meet another organization's.
///
/// ```no_run
/// # async fn example(pdf: Vec<u8>) -> laravel::Result<()> {
/// laravel_organization::storage()?.put("invoices/1001.pdf", pdf).await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// [`Error::NoCurrentOrganization`](crate::Error::NoCurrentOrganization) when none is current.
pub fn storage() -> laravel::Result<OrganizationStorage> {
    Ok(current::organization()
        .ok_or_else(|| Level::Organization.none_current())?
        .storage())
}

impl Organization {
    /// The organization's files, as [`storage()`] gives the current one's.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let logo = acme.storage().get("logo.png").await?;
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn storage(&self) -> OrganizationStorage {
        OrganizationStorage {
            disk: None,
            organization: self.id,
        }
    }
}

/// One organization's directory on a disk, which [`storage()`] and [`Organization::storage`]
/// return. Paths go in and come out relative to it, and can't leave it: the disk refuses `..`.
///
/// ```no_run
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let files = acme.storage().disk("s3").files("invoices").await?; // ["invoices/1001.pdf"]
/// # Ok(()) }
/// ```
///
/// For a disk method it doesn't wrap, give the disk [`path`](Self::path).
#[derive(Clone, Debug)]
pub struct OrganizationStorage {
    /// The disk's name, or `None` for the default disk.
    disk: Option<String>,
    pub(crate) organization: i64,
}

impl OrganizationStorage {
    /// The same organization's directory on another disk.
    ///
    /// ```no_run
    /// # fn example(acme: laravel_organization::Organization) {
    /// let backups = acme.storage().disk("s3");
    /// # }
    /// ```
    #[must_use]
    pub fn disk(&self, name: impl Into<String>) -> Self {
        Self {
            disk: Some(name.into()),
            organization: self.organization,
        }
    }

    /// `path` as the disk has it, as `organizations/42/logo.png`.
    ///
    /// ```no_run
    /// # fn example(acme: laravel_organization::Organization) {
    /// let path = acme.storage().path("logo.png");
    /// # }
    /// ```
    #[must_use]
    pub fn path(&self, path: &str) -> String {
        format!("organizations/{}/{path}", self.organization)
    }

    /// The same directory, its files encrypted with the organization's
    /// [key](Organization::encrypter): what [`put`](EncryptedStorage::put) writes, only
    /// [`get`](EncryptedStorage::get) at the same path, for the same organization, reads, and a
    /// purge, which deletes the key, leaves unreadable in every copy of the disk.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization, pdf: Vec<u8>) -> laravel::Result<()> {
    /// acme.storage().encrypted().put("letters/1.pdf", pdf).await?;
    /// let pdf = acme.storage().encrypted().get("letters/1.pdf").await?;
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn encrypted(&self) -> EncryptedStorage {
        EncryptedStorage {
            storage: self.clone(),
        }
    }

    pub(crate) fn resolve(&self) -> laravel::Result<Disk> {
        disk(self.disk.as_deref())
    }

    /// Writes `contents` to `path`, replacing any file there.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.storage().put("notes.txt", "Hello").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The disk's, such as an invalid path.
    pub async fn put(&self, path: &str, contents: impl Contents) -> laravel::Result<()> {
        self.resolve()?.put(&self.path(path), contents).await
    }

    /// The file at `path`.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let notes = acme.storage().get("notes.txt").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The disk's, such as a missing file.
    pub async fn get(&self, path: &str) -> laravel::Result<Bytes> {
        self.resolve()?.get(&self.path(path)).await
    }

    /// Whether a file is at `path`.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let uploaded = acme.storage().exists("logo.png").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The disk's.
    pub async fn exists(&self, path: &str) -> laravel::Result<bool> {
        self.resolve()?.exists(&self.path(path)).await
    }

    /// Deletes the file at `path`.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.storage().delete("logo.png").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The disk's.
    pub async fn delete(&self, path: &str) -> laravel::Result<()> {
        self.resolve()?.delete(&self.path(path)).await
    }

    /// The file's URL, on a disk that has URLs.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let url = acme.storage().disk("public").url("logo.png").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The disk's.
    pub async fn url(&self, path: &str) -> laravel::Result<String> {
        self.resolve()?.url(&self.path(path)).await
    }

    /// The files in the directory at `path`, `""` for the organization's own, relative to the
    /// organization.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let invoices = acme.storage().files("invoices").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The disk's.
    pub async fn files(&self, path: &str) -> laravel::Result<Vec<String>> {
        let files = self.resolve()?.files(&self.path(path));
        Ok(self.relative(files.try_collect().await?))
    }

    /// The files in the directory at `path` and every directory below it, relative to the
    /// organization.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let everything = acme.storage().all_files("").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The disk's.
    pub async fn all_files(&self, path: &str) -> laravel::Result<Vec<String>> {
        let files = self.resolve()?.all_files(&self.path(path));
        Ok(self.relative(files.try_collect().await?))
    }

    /// Deletes the directory at `path` and everything in it; `""` deletes all of the
    /// organization's files, as an [`OrganizationPurged`](crate::OrganizationPurged) listener
    /// might.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.storage().delete_directory("").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The disk's.
    pub async fn delete_directory(&self, path: &str) -> laravel::Result<()> {
        self.resolve()?.delete_directory(&self.path(path)).await
    }

    fn relative(&self, files: Vec<String>) -> Vec<String> {
        let prefix = self.path("");
        files
            .into_iter()
            .filter_map(|file| file.strip_prefix(&prefix).map(str::to_owned))
            .collect()
    }
}

/// The disk `name`, or the default one, for an organization's files. In a test, only one the test
/// faked: a test's organizations are numbered from 1, as the development database's are, so on
/// the real disk their files would be the development organizations'.
pub(crate) fn disk(name: Option<&str>) -> laravel::Result<Disk> {
    let config = laravel::config();
    let name = name.unwrap_or(&config.filesystems.default);
    let disk = laravel::storage::disk(name)?;
    if config.app.env == Environment::Testing && disk.path("")? == configured_root(name) {
        return Err(laravel::abort_with(
            500,
            format!(
                "A test's organizations are numbered from 1, as the development database's are, so their files on the real `{name}` disk are the development organizations': call `laravel::storage::fake(\"{name}\")?` at the test's start."
            ),
        ));
    }
    Ok(disk)
}

/// Where the disk `name` keeps its files as the application configures it, when that's on this
/// server: a fake's are in a temporary directory instead, and a bucket's nowhere here.
fn configured_root(name: &str) -> Option<PathBuf> {
    let config = laravel::config();
    match config.filesystems.disks.get(name)? {
        DiskConfig::Local(local) => Some(config.app.base_path.join(&local.root)),
        DiskConfig::ReadThrough(through) => configured_root(&through.primary),
        _ => None,
    }
}
