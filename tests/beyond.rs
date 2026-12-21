//! Scoping beyond the database: each organization's data key, the cache, storage, broadcast
//! channels, and the organization and project in the log context.

mod common;

use common::{error, organization, user};
use laravel::broadcast;
use laravel::context;
use laravel::crypt::{Cipher, Encrypter};
use laravel::db::{self, col};
use laravel::event::Event;
use laravel::model::create;
use laravel::storage;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_organization::Error;
use laravel_organization::prelude::*;

/// The organization's key as the database keeps it, encrypted with `APP_KEY`.
async fn stored_key(organization: &Organization) -> Option<String> {
    db::table("organization_keys")
        .filter(col("organization_id").eq(organization.id))
        .value("key")
        .await
        .unwrap()
}

/// Each organization encrypts with a key of its own, the same every time, kept encrypted with
/// `APP_KEY`, and a purge deletes it.
#[laravel::test(app = common::create)]
async fn each_organization_encrypts_with_its_own_key_until_its_purge() {
    storage::fake("local").unwrap();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    let letter = acme
        .encrypter()
        .await
        .unwrap()
        .encrypt_string("Dear parents")
        .unwrap();
    assert_eq!(
        acme.encrypter()
            .await
            .unwrap()
            .decrypt_string(&letter)
            .unwrap(),
        "Dear parents"
    );
    assert!(
        globex
            .encrypter()
            .await
            .unwrap()
            .decrypt_string(&letter)
            .is_err()
    );
    assert!(
        laravel::crypt::decrypt_string(&letter).is_err(),
        "not with APP_KEY"
    );

    let stored = stored_key(&acme).await.unwrap();
    let key = laravel::crypt::decrypt_string(&stored).unwrap();
    assert!(key.starts_with("base64:") && !stored.contains(&key["base64:".len()..]));

    acme.clone().purge().await.unwrap();
    assert_eq!(stored_key(&acme).await, None);
    assert!(stored_key(&globex).await.is_some());
    // ...and a copy of the purged organization gets no new key, which its row's gone to hold.
    let purged = acme.encrypter().await.unwrap_err();
    assert!(
        purged
            .to_string()
            .contains("was purged, and its key with it"),
        "{purged}"
    );
    assert_eq!(stored_key(&acme).await, None);
}

/// An `APP_KEY` the application had before, which it lists in `APP_PREVIOUS_KEYS`.
const PREVIOUS_KEY: &str = "base64:PkAv9wXg9hmd6qYW6lTMKxf47wKHJdBcVCpIDjNlLmI=";

fn after_a_key_rotation() -> Application {
    common::configure()
        .with_env("APP_PREVIOUS_KEYS", PREVIOUS_KEY)
        .create()
}

/// A key kept under an `APP_KEY` from before a rotation still decrypts, with that key in
/// `APP_PREVIOUS_KEYS`.
/// Gives the organization a new key, kept as one made before a rotation is: encrypted with
/// [`PREVIOUS_KEY`].
async fn keep_a_key_under_the_previous_app_key(organization: &Organization) -> String {
    let key = Encrypter::generate_key(Cipher::Aes256Gcm);
    let previous = Encrypter::new(PREVIOUS_KEY, Cipher::Aes256Cbc).unwrap();
    let keys = || db::table("organization_keys");
    keys()
        .filter(col("organization_id").eq(organization.id))
        .delete()
        .await
        .unwrap();
    keys()
        .insert(db::values! {
            organization_id: organization.id,
            key: previous.encrypt_string(&key).unwrap(),
            created_at: laravel::now(),
        })
        .await
        .unwrap();
    key
}

#[laravel::test(app = after_a_key_rotation)]
async fn a_key_kept_under_a_previous_app_key_still_decrypts() {
    let acme = organization("Acme", &user("Taylor").await).await;
    let key = keep_a_key_under_the_previous_app_key(&acme).await;

    let letter = Encrypter::new(&key, Cipher::Aes256Gcm)
        .unwrap()
        .encrypt_string("Dear parents")
        .unwrap();
    let encrypter = acme.encrypter().await.unwrap();
    assert_eq!(encrypter.decrypt_string(&letter).unwrap(), "Dear parents");
}

/// A key kept under an `APP_KEY` the application no longer has, as after a rotation that left it
/// out of `APP_PREVIOUS_KEYS`, fails naming the variable.
#[laravel::test(app = common::create)]
async fn a_key_under_an_app_key_since_rotated_away_says_where_it_goes() {
    let acme = organization("Acme", &user("Taylor").await).await;
    keep_a_key_under_the_previous_app_key(&acme).await;

    let failed = acme.encrypter().await.unwrap_err();

    assert!(failed.to_string().contains("APP_PREVIOUS_KEYS"), "{failed}");
}

/// `encrypter()` is the current organization's, as `storage()` is.
#[laravel::test(app = common::create)]
async fn the_current_organization_encrypts_with_its_own_key() {
    let acme = organization("Acme", &user("Taylor").await).await;

    let outside = laravel_organization::encrypter().await.unwrap_err();
    assert_eq!(error(&outside), Error::NoCurrentOrganization);
    let sealed = acme
        .execute(|| async {
            let encrypter = laravel_organization::encrypter().await?;
            Ok(encrypter.encrypt_string("Dear parents")?)
        })
        .await
        .unwrap();
    let opened = acme.encrypter().await.unwrap().decrypt_string(&sealed);
    assert_eq!(opened.ok().as_deref(), Some("Dear parents"));
}

/// The first `encrypter()` stores the organization's key for good, even inside a transaction that
/// then rolls back, so what it encrypted, as a file the request wrote to a disk, still decrypts.
#[laravel::test(app = common::create)]
async fn a_key_made_in_a_transaction_that_rolls_back_stays() {
    let acme = organization("Acme", &user("Taylor").await).await;

    let mut sealed = None;
    let failed = db::transaction(async |_| {
        sealed = Some(acme.encrypter().await?.encrypt_string("Dear parents")?);
        Err::<(), _>(laravel::abort(500))
    })
    .await;
    assert!(failed.is_err());

    let decrypted = acme
        .encrypter()
        .await
        .unwrap()
        .decrypt_string(&sealed.unwrap());
    assert_eq!(decrypted.ok().as_deref(), Some("Dear parents"));
}

#[laravel::test(app = common::create)]
async fn each_organization_has_its_own_cache_keys() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    acme.cache().put("stats", 7, 10.minutes()).await.unwrap();
    assert_eq!(acme.cache().get::<i64>("stats").await.unwrap(), Some(7));
    assert_eq!(globex.cache().get::<i64>("stats").await.unwrap(), None);
    assert_eq!(laravel::cache::get::<i64>("stats").await.unwrap(), None);
    assert_eq!(
        acme.cache().key("stats"),
        format!("organization:{}:stats", acme.id)
    );

    // The current organization's, inside it...
    let current = acme
        .execute(|| async { laravel_organization::cache()?.get::<i64>("stats").await })
        .await
        .unwrap();
    assert_eq!(current, Some(7));
    let computed = globex
        .execute(|| async {
            laravel_organization::cache()?
                .remember("stats", 10.minutes(), async || Ok(3))
                .await
        })
        .await
        .unwrap();
    assert_eq!(computed, 3);
    assert_eq!(acme.cache().get::<i64>("stats").await.unwrap(), Some(7));

    assert!(acme.cache().forget("stats").await.unwrap());
    let none = laravel_organization::cache().unwrap_err();
    assert_eq!(error(&none), Error::NoCurrentOrganization);
}

#[laravel::test(app = common::create)]
async fn each_organization_has_its_own_files() {
    let disk = storage::fake("local").unwrap();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;

    acme.storage()
        .put("invoices/1001.pdf", "Acme's invoice")
        .await
        .unwrap();
    disk.assert_exists(&format!("organizations/{}/invoices/1001.pdf", acme.id))
        .await;
    assert!(!globex.storage().exists("invoices/1001.pdf").await.unwrap());
    assert_eq!(
        acme.storage().files("invoices").await.unwrap(),
        ["invoices/1001.pdf"]
    );
    assert_eq!(
        acme.storage().all_files("").await.unwrap(),
        ["invoices/1001.pdf"]
    );
    let current = acme
        .execute(|| async {
            laravel_organization::storage()?
                .get("invoices/1001.pdf")
                .await
        })
        .await
        .unwrap();
    assert_eq!(&current[..], b"Acme's invoice");

    // A path can't climb out to another organization's files...
    let escape = format!("../{}/invoices/1001.pdf", acme.id);
    assert!(globex.storage().get(&escape).await.is_err());
    assert!(globex.storage().put(&escape, "overwritten").await.is_err());

    acme.storage().delete_directory("").await.unwrap();
    assert!(acme.storage().all_files("").await.unwrap().is_empty());
    assert_eq!(
        error(&laravel_organization::storage().unwrap_err()),
        Error::NoCurrentOrganization
    );
}

/// An event on its organization's channel, named in the attribute by its `organization` field.
#[derive(Event)]
#[event(broadcast(private = "organizations.{organization}.invoices"))]
pub struct InvoicePaid {
    pub organization: Organization,
    pub number: String,
}

#[laravel::test(app = common::create)]
async fn broadcasts_go_to_the_organizations_channels() {
    let broadcasts = broadcast::fake();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;

    assert_eq!(
        acme.channel("invoices").unwrap(),
        broadcast::Channel::private("organizations.acme.invoices").unwrap()
    );
    acme.broadcast("exports")
        .send("export.progress", json!({ "percent": 75 }))
        .await
        .unwrap();
    InvoicePaid {
        organization: acme.clone(),
        number: "1001".into(),
    }
    .dispatch()
    .await
    .unwrap();

    assert_eq!(
        broadcasts.broadcast_named("export.progress")[0].channels,
        ["private-organizations.acme.exports"]
    );
    broadcasts.assert_broadcasted_where::<InvoicePaid>(|event| {
        event.channels == ["private-organizations.acme.invoices"]
    });
}

fn with_reverb() -> Application {
    common::configure()
        .with_envs([
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "app"),
            ("REVERB_APP_KEY", "key"),
            ("REVERB_APP_SECRET", "secret"),
        ])
        .create()
}

#[laravel::test(app = with_reverb)]
async fn only_members_may_subscribe_to_an_organizations_channels(app: Application) {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let mut acme = organization("Acme", &taylor).await;
    organization("Globex", &dana).await;
    let subscribe = |user: &common::User, channel: &str| {
        app.post("/broadcasting/auth")
            .acting_as(user)
            .json(json!({ "socket_id": "1234.5678", "channel_name": channel }))
    };

    subscribe(&taylor, "private-organizations.acme")
        .await
        .assert_ok();
    subscribe(&taylor, "private-organizations.acme.invoices")
        .await
        .assert_ok()
        .assert_json_path_where("auth", |auth: String| auth.starts_with("key:"));
    subscribe(&dana, "private-organizations.acme.invoices")
        .await
        .assert_forbidden();
    subscribe(&taylor, "private-organizations.globex.invoices")
        .await
        .assert_forbidden();
    subscribe(&taylor, "private-organizations.nowhere.invoices")
        .await
        .assert_forbidden();

    acme.suspend().await.unwrap();
    subscribe(&taylor, "private-organizations.acme.invoices")
        .await
        .assert_forbidden();
}

#[laravel::test(app = common::create)]
async fn log_lines_carry_the_organization_and_project() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let website = create!(acme.projects() { name: "Website" }).await.unwrap();

    let inside = acme
        .execute(|| async { Ok(context::get::<i64>("organization_id")) })
        .await
        .unwrap();
    assert_eq!(inside, Some(acme.id));
    let both = website
        .execute(|| async {
            Ok((
                context::get::<i64>("organization_id"),
                context::get::<i64>("project_id"),
            ))
        })
        .await
        .unwrap();
    assert_eq!(both, (Some(acme.id), Some(website.id)));
    assert_eq!(context::get::<i64>("organization_id"), None);
    assert_eq!(context::get::<i64>("project_id"), None);
}

#[laravel::test(app = common::create)]
async fn a_requests_log_context_has_its_organization(app: Application) {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;

    app.get("/log-context")
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await
        .assert_ok()
        .assert_json_path("organization_id", acme.id);
}

/// Signed in as Dana by an admin of Acme, the admin can't subscribe to Dana's other
/// organizations' channels.
#[laravel::test(app = with_reverb)]
async fn an_impersonation_subscribes_to_its_organizations_channels_only(app: Application) {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let sam = user("Sam").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &sam).await;
    acme.add_member(&dana, Role::Member).await.unwrap();
    globex.add_member(&dana, Role::Member).await.unwrap();

    let started = app
        .post(format!("/impersonate/{}", dana.id))
        .header("x-organization", "acme")
        .acting_as(&taylor)
        .await;
    started.assert_ok();
    let subscribe = |channel: &str| {
        app.post("/broadcasting/auth")
            .with_cookies_from(&started)
            .json(json!({ "socket_id": "1234.5678", "channel_name": channel }))
    };
    subscribe("private-organizations.acme.invoices")
        .await
        .assert_ok();
    subscribe("private-organizations.globex.invoices")
        .await
        .assert_forbidden();
}
