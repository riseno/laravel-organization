use laravel::cache::{Lock, Repository};
use laravel::time::ZonedDateTimeArithmetic;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::scoping::scope::Level;
use crate::{Organization, http::current};

/// The current organization's cache: the default store's, with every key under
/// `organization:{id}:`, so two organizations' `stats` are two entries.
///
/// ```no_run
/// use laravel::time::ToSpan;
///
/// # async fn count() -> laravel::Result<u64> { Ok(1) }
/// # async fn example() -> laravel::Result<()> {
/// let invoices = laravel_organization::cache()?
///     .remember("invoices:count", 10.minutes(), async || count().await)
///     .await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// [`Error::NoCurrentOrganization`](crate::Error::NoCurrentOrganization) when none is current.
pub fn cache() -> laravel::Result<OrganizationCache> {
    Ok(current::organization()
        .ok_or_else(|| Level::Organization.none_current())?
        .cache())
}

impl Organization {
    /// The organization's cache, as [`cache()`] gives the current one's.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.cache().put("theme", "dark", 1.day()).await?;
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn cache(&self) -> OrganizationCache {
        OrganizationCache {
            store: None,
            prefix: format!("organization:{}:", self.id),
        }
    }
}

/// One organization's part of a cache store, which [`cache()`] and [`Organization::cache`]
/// return. It's the framework's [`Repository`] with the organization in every key; anything it
/// doesn't wrap takes [`key`](Self::key):
///
/// ```no_run
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let cache = acme.cache();
/// let visits = laravel::cache::touch(&cache.key("visits"), std::time::Duration::from_secs(60)).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub struct OrganizationCache {
    /// The store's name, or `None` for the default store.
    store: Option<String>,
    prefix: String,
}

impl OrganizationCache {
    /// The same organization's part of another store.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let reports = acme.cache().store("redis");
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn store(&self, name: impl Into<String>) -> Self {
        Self {
            store: Some(name.into()),
            prefix: self.prefix.clone(),
        }
    }

    fn repository(&self) -> laravel::Result<Repository> {
        match &self.store {
            Some(name) => laravel::cache::store(name),
            None => laravel::cache::manager().default_store(),
        }
    }

    /// `key` as this organization's cache gives it to the store, as `organization:42:stats`,
    /// which the store keeps under the cache's prefix too.
    ///
    /// ```no_run
    /// # fn example(acme: laravel_organization::Organization) {
    /// assert_eq!(acme.cache().key("stats"), format!("organization:{}:stats", acme.id));
    /// # }
    /// ```
    #[must_use]
    pub fn key(&self, key: &str) -> String {
        format!("{}{key}", self.prefix)
    }

    /// The value at `key`, or `None`.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let theme: Option<String> = acme.cache().get("theme").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The store's, and a value that doesn't decode as `T`.
    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> laravel::Result<Option<T>> {
        self.repository()?.get(&self.key(key)).await
    }

    /// Whether `key` has a value.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let cached = acme.cache().has("theme").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The store's, and a store that can't be made.
    pub async fn has(&self, key: &str) -> laravel::Result<bool> {
        self.repository()?.has(&self.key(key)).await
    }

    /// Stores `value` at `key` for `ttl`.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.cache().put("theme", "dark", 1.day()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The store's, and a store that can't be made.
    pub async fn put(
        &self,
        key: &str,
        value: impl Serialize,
        ttl: impl Into<ZonedDateTimeArithmetic>,
    ) -> laravel::Result<()> {
        self.repository()?.put(&self.key(key), value, ttl).await
    }

    /// Stores `value` at `key` unless it has one, and returns whether it stored it.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// if acme.cache().add("report:started", true, 10.minutes()).await? {
    ///     // This request makes the report...
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The store's, and a store that can't be made.
    pub async fn add(
        &self,
        key: &str,
        value: impl Serialize,
        ttl: impl Into<ZonedDateTimeArithmetic>,
    ) -> laravel::Result<bool> {
        self.repository()?.add(&self.key(key), value, ttl).await
    }

    /// The value at `key`, or what `callback` returns, which it then stores for `ttl`.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let total: u64 = acme.cache().remember("total", 10.minutes(), async || Ok(42)).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The store's, and the callback's.
    pub async fn remember<T, F, Fut>(
        &self,
        key: &str,
        ttl: impl Into<ZonedDateTimeArithmetic>,
        callback: F,
    ) -> laravel::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = laravel::Result<T>>,
    {
        self.repository()?
            .remember(&self.key(key), ttl, callback)
            .await
    }

    /// The value at `key`, which it removes.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let notice: Option<String> = acme.cache().pull("notice").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The store's, and a value that doesn't decode as `T`.
    pub async fn pull<T: DeserializeOwned>(&self, key: &str) -> laravel::Result<Option<T>> {
        self.repository()?.pull(&self.key(key)).await
    }

    /// Removes `key`, and returns whether it had a value.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.cache().forget("theme").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The store's, and a store that can't be made.
    pub async fn forget(&self, key: &str) -> laravel::Result<bool> {
        self.repository()?.forget(&self.key(key)).await
    }

    /// Adds `by` to the counter at `key`, and returns the new value, or `None` when there's no
    /// counter.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let visits = acme.cache().increment("visits", 1).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The store's, and a store that can't be made.
    pub async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        self.repository()?.increment(&self.key(key), by).await
    }

    /// A lock of this organization's, as the framework's
    /// [`cache::lock`](laravel::cache::lock) gives.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let lock = acme.cache().lock("billing", 10.seconds())?;
    /// if lock.acquire().await? {
    ///     // ...
    ///     lock.release().await?;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// A store that can't be made.
    pub fn lock(
        &self,
        name: &str,
        ttl: impl Into<ZonedDateTimeArithmetic>,
    ) -> laravel::Result<Lock> {
        Ok(self.repository()?.lock(&self.key(name), ttl))
    }
}
