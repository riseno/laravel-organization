use laravel::crypt::{Cipher, Encrypter};
use laravel::db::{self, col, values};

use crate::scoping::scope::Level;
use crate::{Organization, central, http::current};

/// The table of each organization's data key, encrypted with `APP_KEY`.
const KEYS: &str = "organization_keys";

/// The current organization's [`encrypter`](Organization::encrypter), as [`storage()`](crate::storage)
/// gives its files.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// let sealed = laravel_organization::encrypter().await?.encrypt_string("Dear parents, ..")?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// [`Error::NoCurrentOrganization`](crate::Error::NoCurrentOrganization) when none is current, and
/// [`Organization::encrypter`]'s.
pub async fn encrypter() -> laravel::Result<Encrypter> {
    current::organization()
        .ok_or_else(|| Level::Organization.none_current())?
        .encrypter()
        .await
}

impl Organization {
    /// An encrypter with the organization's own key, for what only it should read: a column the
    /// application encrypts with it holds text the database can't read without the key, and a
    /// [purge](Self::purge) deletes the key, so what it encrypted can't be read again, though the
    /// rows are in backups.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let encrypter = acme.encrypter().await?;
    /// let letter = encrypter.encrypt_string("Dear parents, ..")?; // keep it in a text column
    /// assert_eq!(encrypter.decrypt_string(&letter)?, "Dear parents, ..");
    /// # Ok(()) }
    /// ```
    ///
    /// It's the framework's [`Encrypter`], with `encrypt_string`, `decrypt_string`, `encrypt` and
    /// `decrypt`, over an AES-256-GCM key of the organization's: made with the organization, so it
    /// commits or rolls back with its row, the same on every server, and kept in the central
    /// `organization_keys` table encrypted with `APP_KEY`. An organization made before 0.4 gets its
    /// key the first time it's asked for, in the transaction that asks, if any: one that rolls back
    /// takes the key with it, so `organization:keys` makes them all once, outside one. Rotate
    /// `APP_KEY` with the old key in `APP_PREVIOUS_KEYS`, which decrypts the organizations' keys,
    /// keep it there, and keep `APP_CIPHER`: without them, every organization's key is lost.
    /// A backup taken before a purge still holds the purged organization's key, encrypted with
    /// `APP_KEY`, until the backup expires.
    ///
    /// # Errors
    ///
    /// Fails without an `APP_KEY`, for an organization that was purged, when the stored key
    /// doesn't decrypt with `APP_KEY` or one of `APP_PREVIOUS_KEYS`, and with the database's
    /// errors.
    pub async fn encrypter(&self) -> laravel::Result<Encrypter> {
        encrypter_of(self.id).await
    }
}

/// The encrypter of the organization whose id is `id`, as [`Organization::encrypter`] gives it.
pub(crate) async fn encrypter_of(id: i64) -> laravel::Result<Encrypter> {
    let stored = match stored_key(id, false).await? {
        Some(stored) => stored,
        None => {
            let key = Encrypter::generate_key(Cipher::Aes256Gcm);
            // An integer, a text column of any length and a timestamp, none of them NULL, so
            // `insert_or_ignore` skips only another server's key on every driver...
            let row = values! {
                organization_id: id,
                key: laravel::crypt::encrypt_string(&key)?,
                created_at: laravel::now(),
            };
            if let Err(error) = central(|| db::table(KEYS).insert_or_ignore(row)).await {
                // The foreign key refuses a key for an organization whose row is gone...
                let gone = db::is_foreign_key_violation(&error);
                return Err(if gone { purged() } else { error });
            }
            // ...and whichever key was stored first is everyone's, read with a lock so MySQL's
            // transaction sees one stored after its first read. MySQL ignores the foreign key's
            // refusal too, so a purged organization's key isn't there.
            stored_key(id, true).await?.ok_or_else(purged)?
        }
    };
    let key = laravel::crypt::decrypt_string(&stored).map_err(|_| {
        laravel::abort_with(
            500,
            "The organization's key doesn't decrypt with `APP_KEY`, as it was encrypted with an earlier `APP_KEY`: put that one in `APP_PREVIOUS_KEYS`, and keep it there.",
        )
    })?;
    Ok(Encrypter::new(key, Cipher::Aes256Gcm)?)
}

async fn stored_key(id: i64, locked: bool) -> laravel::Result<Option<String>> {
    central(|| {
        db::table(KEYS)
            .filter(col("organization_id").eq(id))
            .when(locked, db::Builder::shared_lock)
            .value("key")
    })
    .await
}

/// What asking a purged organization's copy for its key fails with.
fn purged() -> laravel::Error {
    laravel::abort_with(
        500,
        "This organization was purged, and its key with it: what the key encrypted can't be read again.",
    )
}
