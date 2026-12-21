//! Suspending an organization, trashing it for a grace period before the daily purge, and
//! exporting its rows.

mod common;

use common::{Employee, Invoice, InvoiceLine, Task, error, organization, user};
use laravel::event;
use laravel::feature::{HasFeatures, flag};
use laravel::model::{create, update};
use laravel::storage;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_organization::prelude::*;
use laravel_organization::{
    Error, ExportFile, OrganizationExported, OrganizationPurged, OrganizationServiceProvider,
    OrganizationSuspended, OrganizationUnsuspended,
};

struct World {
    taylor: common::User,
    acme: Organization,
    globex: Organization,
}

/// Acme and Globex, each with an invoice and its line, a project and its task, and a member.
async fn world() -> World {
    let taylor = user("Taylor").await;
    let dana = user("Dana").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    for organization in [&acme, &globex] {
        organization.add_member(&dana, Role::Member).await.unwrap();
        let invoice = organization
            .execute(|| create!(Invoice { number: "1001" }))
            .await
            .unwrap();
        organization
            .execute(|| {
                create!(InvoiceLine {
                    invoice_id: invoice.id,
                    description: "Hosting"
                })
            })
            .await
            .unwrap();
        let website = create!(organization.projects() { name: "Website" })
            .await
            .unwrap();
        website
            .execute(|| create!(Task { title: "Launch" }))
            .await
            .unwrap();
    }
    World {
        taylor,
        acme,
        globex,
    }
}

#[laravel::test(app = common::create)]
async fn a_suspended_organization_is_refused_until_its_unsuspended(app: Application) {
    let events = event::fake()
        .only::<OrganizationSuspended>()
        .only::<OrganizationUnsuspended>();
    let World {
        taylor, mut acme, ..
    } = world().await;
    let stranger = user("Sam").await;
    let dashboard = |user: &common::User| {
        app.get("/dashboard")
            .header("x-organization", "acme")
            .acting_as(user)
    };

    acme.suspend().await.unwrap();
    assert!(acme.suspended());
    dashboard(&taylor)
        .await
        .assert_forbidden()
        .assert_see("Acme is suspended");
    dashboard(&taylor)
        .header("accept", "application/json")
        .await
        .assert_forbidden()
        .assert_json_path("message", json!("Acme is suspended. Ask its owner, or support, to restore it; nothing in it was deleted."));
    // Someone outside it doesn't learn that it's suspended...
    dashboard(&stranger)
        .await
        .assert_forbidden()
        .assert_dont_see("suspended");

    acme.unsuspend().await.unwrap();
    dashboard(&taylor).await.assert_ok();
    events.assert_dispatched_times::<OrganizationSuspended>(1);
    events.assert_dispatched_times::<OrganizationUnsuspended>(1);
}

/// A job or a command can't add a project to a suspended or trashed organization, which would
/// take a place in its plan.
#[laravel::test(app = common::create)]
async fn a_suspended_or_trashed_organization_gets_no_new_project() {
    let taylor = user("Taylor").await;
    let mut acme = organization("Acme", &taylor).await;
    acme.suspend().await.unwrap();
    let suspended = acme
        .execute(|| create!(Project { name: "Website" }))
        .await
        .unwrap_err();
    assert!(
        matches!(error(&suspended), Error::Suspended { .. }),
        "{suspended}"
    );
    acme.unsuspend().await.unwrap();
    acme.trash().await.unwrap();
    let trashed = acme
        .execute(|| create!(Project { name: "Website" }))
        .await
        .unwrap_err();
    assert!(
        matches!(error(&trashed), Error::OrganizationNotFound(_)),
        "{trashed}"
    );
    let projects = without_organization_scope(Project::query().count()).await;
    assert_eq!(projects.unwrap(), 0);
}

/// Every row of these tables that belongs to the organization, read across tenants.
async fn rows_of(organization: &Organization) -> [u64; 4] {
    let id = organization.id;
    without_organization_scope(async {
        [
            Invoice::query()
                .filter(Invoice::organization_id.eq(id))
                .count()
                .await
                .unwrap(),
            InvoiceLine::query()
                .filter(InvoiceLine::organization_id.eq(id))
                .count()
                .await
                .unwrap(),
            Project::query()
                .filter(Project::organization_id.eq(id))
                .count()
                .await
                .unwrap(),
            organization.members().await.unwrap().len() as u64,
        ]
    })
    .await
}

#[laravel::test(app = common::create)]
async fn a_trashed_organization_is_purged_after_its_grace_period(app: Application) {
    storage::fake("local").unwrap();
    let events = event::fake().only::<OrganizationPurged>();
    let World {
        mut acme, globex, ..
    } = world().await;

    acme.trash().await.unwrap();
    app.travel(29.days());
    app.command("organization:purge").await.assert_successful();
    assert!(Organization::find(acme.id).await.unwrap().is_some());

    app.travel(2.days());
    app.command("organization:purge")
        .await
        .assert_successful()
        .assert_error_output_contains("Purged Acme (`acme`)");
    assert!(Organization::find(acme.id).await.unwrap().is_none());
    let tasks = without_organization_scope(Task::all()).await.unwrap();
    assert_eq!(tasks.len(), 1, "only Globex's task is left");
    assert_eq!(rows_of(&globex).await, [1, 1, 1, 2]);
    events.assert_dispatched_where::<OrganizationPurged>(|event| event.organization.id == acme.id);
}

#[laravel::test(app = common::create)]
async fn restoring_before_the_grace_period_ends_keeps_everything(app: Application) {
    let World { mut acme, .. } = world().await;

    acme.trash().await.unwrap();
    app.travel(10.days());
    acme.restore().await.unwrap();
    app.travel(30.days());
    app.command("organization:purge").await.assert_successful();

    assert_eq!(rows_of(&acme).await, [1, 1, 1, 2]);
}

#[laravel::test(app = common::create)]
async fn purge_deletes_rows_whose_foreign_keys_dont_cascade() {
    storage::fake("local").unwrap();
    let World { acme, globex, .. } = world().await;
    let held = without_organization_scope(laravel::db::transaction(async |_| {
        Invoice::query()
            .filter(Invoice::organization_id.eq(acme.id))
            .delete()
            .await
    }))
    .await
    .unwrap_err();
    assert!(laravel::db::is_foreign_key_violation(&held), "{held}");

    acme.clone().purge().await.unwrap();

    assert!(Organization::find(acme.id).await.unwrap().is_none());
    let lines = without_organization_scope(InvoiceLine::all())
        .await
        .unwrap();
    assert!(lines.iter().all(|line| line.organization_id == globex.id));
    assert_eq!(lines.len(), 1);
}

fn organizations_only() -> Application {
    common::organizations_only().create()
}

#[laravel::test(app = organizations_only)]
async fn purge_without_projects_skips_their_tables() {
    storage::fake("local").unwrap();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    acme.execute(|| create!(Invoice { number: "1001" }))
        .await
        .unwrap();

    let export = acme.export().await.unwrap();
    assert_eq!(export["invoices"].as_array().unwrap().len(), 1);
    assert!(export.get("projects").is_none());
    acme.clone().purge().await.unwrap();
    assert!(Organization::find(acme.id).await.unwrap().is_none());
}

#[laravel::test(app = common::create)]
async fn the_purge_runs_daily(app: Application) {
    app.command("schedule:list")
        .await
        .assert_successful()
        .assert_output_contains("organization:purge");
}

#[laravel::test(app = common::create)]
async fn an_export_has_the_organizations_rows_and_no_one_elses() {
    let World { acme, .. } = world().await;
    acme.invite_link().create().await.unwrap();
    // An organization database's table, in the one database every organization shares here...
    laravel::db::default_connection()
        .unwrap()
        .schema()
        .create("employees", |table| {
            table.id();
            table.string("email");
            table.timestamps();
        })
        .await
        .unwrap();
    create!(Employee {
        email: "sam@globex.test"
    })
    .await
    .unwrap();

    let export = acme.export().await.unwrap();

    assert_eq!(export["organization"]["slug"], "acme");
    assert_eq!(export["memberships"].as_array().unwrap().len(), 1);
    let invitation = &export["invitations"][0];
    assert!(invitation.get("token_hash").is_none(), "{invitation}");
    for table in ["invoices", "invoice_lines", "projects", "tasks"] {
        let rows = export[table].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{table}: {rows:?}");
    }
    assert!(
        export["invoices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|invoice| invoice["organization_id"] == acme.id)
    );
    assert!(export.get("employees").is_none(), "every organization's");
}

/// A database for each organization, and project models' tables on the central database too, as
/// one kept there or left from a shared database, with every organization's rows.
fn with_central_project_tables() -> Application {
    common::configure_with(OrganizationServiceProvider::new().isolation(common::isolation()))
        .create()
}

/// With a database each, the central database's project model tables are read for the
/// organization's projects' rows: Globex's task there isn't in Acme's export.
#[laravel::test(app = with_central_project_tables)]
async fn an_export_has_no_other_organizations_rows_of_the_central_database() {
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    let website = create!(globex.projects() { name: "Website" })
        .await
        .unwrap();
    without_organization_scope(laravel::db::table("tasks").insert(laravel::db::values! {
        project_id: website.id,
        title: "Globex's",
        created_at: laravel::now(),
        updated_at: laravel::now(),
    }))
    .await
    .unwrap();

    let export = acme.export().await.unwrap();

    assert_eq!(export["tasks"], serde_json::json!([]), "{export}");
}

#[laravel::test(app = common::create)]
async fn an_export_may_be_written_to_a_disk() {
    let local = storage::fake("local").unwrap();
    let events = event::fake().only::<OrganizationExported>();
    let World { acme, .. } = world().await;

    let backup = acme.export().store("backups/acme.json").await.unwrap();
    let file = acme.export().disk("local").await.unwrap();

    assert_eq!(
        (backup.disk.as_deref(), backup.path.as_str()),
        (None, "backups/acme.json")
    );
    let written: serde_json::Value =
        serde_json::from_slice(&local.get(&backup.path).await.unwrap()).unwrap();
    assert_eq!(written["organization"]["name"], "Acme");
    // ...and on a disk without a path, among the organization's files, as its event says, with a
    // download of it.
    assert_eq!(file.disk.as_deref(), Some("local"));
    assert!(
        file.path
            .starts_with(&format!("organizations/{}/exports/", acme.id))
            && file.path.ends_with(".json"),
        "{file:?}"
    );
    local.assert_exists(&file.path).await;
    events.assert_dispatched_where::<OrganizationExported>(|event| {
        event.path.as_ref() == Some(&file.path) && event.disk.as_deref() == Some("local")
    });
    let url = file.temporary_url(1.hours()).await.unwrap();
    assert!(
        url.contains(&file.path) && url.contains("expires="),
        "{url}"
    );
}

/// Each entry of the zip, as Python's `zipfile` reads it after checking every entry's CRC: an
/// implementation of its own, not this package's.
fn unzipped(zip: &[u8]) -> serde_json::Map<String, serde_json::Value> {
    let file = std::env::temp_dir().join(format!(
        "laravel-organization-{}.zip",
        laravel::str::random(8)
    ));
    std::fs::write(&file, zip).unwrap();
    let read = std::process::Command::new("python3")
        .arg("-c")
        .arg(
            "import json, sys, zipfile\n\
             archive = zipfile.ZipFile(sys.argv[1])\n\
             assert archive.testzip() is None\n\
             print(json.dumps({entry.filename: archive.read(entry).hex() for entry in archive.infolist()}))",
        )
        .arg(&file)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&file);
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    serde_json::from_slice(&read.stdout).unwrap()
}

/// An export with files is a zip of the export's JSON and every file of the organization's, a
/// large one too, and none of another's, with a signed download.
#[laravel::test(app = common::create)]
async fn an_export_with_files_is_a_zip_of_the_rows_and_the_files() {
    let local = storage::fake("local").unwrap();
    let events = event::fake().only::<OrganizationExported>();
    let World { acme, globex, .. } = world().await;
    let photo: Vec<u8> = (0..3_000_000_u32).map(|i| (i % 251) as u8).collect();
    acme.storage()
        .put("letters/1.pdf", "%PDF-1.7")
        .await
        .unwrap();
    acme.storage()
        .put("photo.jpg", photo.clone())
        .await
        .unwrap();
    globex
        .storage()
        .put("theirs.txt", "Globex's")
        .await
        .unwrap();

    let archive = acme.export().with_files().await.unwrap();

    assert!(archive.disk.is_none());
    assert!(
        archive
            .path
            .starts_with(&format!("organizations/{}/exports/", acme.id))
            && archive.path.ends_with(".zip"),
        "{archive:?}"
    );
    let entries = unzipped(&local.get(&archive.path).await.unwrap());
    let mut names: Vec<_> = entries.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["export.json", "files/letters/1.pdf", "files/photo.jpg"]
    );
    let entry = |name: &str| hex::decode(entries[name].as_str().unwrap()).unwrap();
    assert_eq!(entry("files/photo.jpg"), photo);
    assert_eq!(entry("files/letters/1.pdf"), b"%PDF-1.7");
    let json: serde_json::Value = serde_json::from_slice(&entry("export.json")).unwrap();
    assert_eq!(json["organization"]["id"], acme.id);
    assert_eq!(json["invoices"].as_array().unwrap().len(), 1);
    events.assert_dispatched_where::<OrganizationExported>(|event| {
        event.path.as_ref() == Some(&archive.path) && event.disk.is_none()
    });

    let url = archive.temporary_url(24.hours()).await.unwrap();
    assert!(
        url.contains(&archive.path) && url.contains("expires="),
        "{url}"
    );
}

/// An export's zip holds the files `storage().encrypted()` wrote decrypted, a large one and an
/// empty one too, so its owner can read them, and the rest as they're stored; one changed since
/// fails the export, naming it.
#[laravel::test(app = common::create)]
async fn an_export_with_files_decrypts_the_encrypted_ones() {
    let local = storage::fake("local").unwrap();
    let World { acme, .. } = world().await;
    let photo: Vec<u8> = (0..3_000_000_u32).map(|i| (i % 251) as u8).collect();
    let files = acme.storage().encrypted();
    files.put("photos/7.jpg", photo.clone()).await.unwrap();
    files.put("empty.txt", "").await.unwrap();
    acme.storage().put("plain.txt", "As stored").await.unwrap();

    let archive = acme.export().with_files().await.unwrap();

    let entries = unzipped(&local.get(&archive.path).await.unwrap());
    let entry = |name: &str| hex::decode(entries[name].as_str().unwrap()).unwrap();
    assert_eq!(entry("files/photos/7.jpg"), photo);
    assert!(entry("files/empty.txt").is_empty());
    assert_eq!(entry("files/plain.txt"), b"As stored");

    let stored = acme.storage().path("photos/7.jpg");
    let mut changed = local.get(&stored).await.unwrap().to_vec();
    changed[1_000_000] ^= 0x01;
    local.put(&stored, changed).await.unwrap();
    let failed = acme.export().with_files().await.unwrap_err().to_string();
    assert!(
        failed.contains("`photos/7.jpg` doesn't decrypt"),
        "{failed}"
    );
}

/// The export's download, in a request of `organization`'s by `user`, from the cache, where an
/// application might keep the `ExportFile` until it's downloaded.
async fn downloaded(
    app: &Application,
    user: &common::User,
    organization: &str,
    file: &ExportFile,
) -> laravel::testing::TestResponse {
    laravel::cache::put("export", file, 10.minutes())
        .await
        .unwrap();
    app.get("/exports/download")
        .header("x-organization", organization)
        .acting_as(user)
        .await
}

/// An encrypted export, its zip or its JSON, is written encrypted with the organization's key, so
/// none of it is on the disk in the clear, and downloads decrypted, named for the organization, as
/// `storage().encrypted()` reads it too; it has no URL, which would download what its owner can't
/// open. A plain export downloads as it's stored.
#[laravel::test(app = common::create)]
async fn an_encrypted_export_is_written_encrypted_and_downloads_decrypted(app: Application) {
    let local = storage::fake("local").unwrap();
    let World { taylor, acme, .. } = world().await;
    acme.storage()
        .encrypted()
        .put("letters/1.pdf", "%PDF-1.7 Dear parents")
        .await
        .unwrap();
    acme.storage().put("plain.txt", "As stored").await.unwrap();
    let download = async |file: &ExportFile| downloaded(&app, &taylor, "acme", file).await;

    let zip = acme.export().with_files().encrypted().await.unwrap();

    assert!(
        zip.path
            .starts_with(&format!("organizations/{}/exports/", acme.id))
            && zip.path.ends_with(".zip"),
        "{zip:?}"
    );
    let stored = local.get(&zip.path).await.unwrap();
    assert!(stored.starts_with(b"LOFILE\x01"));
    for plaintext in [
        "Dear parents",
        "As stored",
        "export.json",
        "\"slug\": \"acme\"",
    ] {
        let found = stored
            .windows(plaintext.len())
            .any(|bytes| bytes == plaintext.as_bytes());
        assert!(!found, "{plaintext} is on the disk");
    }
    let downloaded = download(&zip).await;
    downloaded.assert_ok().assert_download("acme.zip");
    let entries = unzipped(downloaded.bytes());
    let mut names: Vec<_> = entries.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["export.json", "files/letters/1.pdf", "files/plain.txt"]
    );
    let entry = |name: &str| hex::decode(entries[name].as_str().unwrap()).unwrap();
    assert_eq!(entry("files/letters/1.pdf"), b"%PDF-1.7 Dear parents");
    assert_eq!(entry("files/plain.txt"), b"As stored");
    let json: serde_json::Value = serde_json::from_slice(&entry("export.json")).unwrap();
    assert_eq!(json["organization"]["id"], acme.id);
    let relative = zip.path.strip_prefix(&acme.storage().path("")).unwrap();
    let read = acme.storage().encrypted().get(relative).await.unwrap();
    assert_eq!(read, downloaded.bytes());
    let refused = zip.temporary_url(24.hours()).await.unwrap_err();
    assert!(
        refused.to_string().contains("`file.download().await`"),
        "{refused}"
    );

    // ...its JSON, at a path outside the organization's files too...
    for json in [
        acme.export().encrypted().await.unwrap(),
        acme.export()
            .encrypted()
            .store("backups/acme.json")
            .await
            .unwrap(),
    ] {
        assert!(local.get(&json.path).await.unwrap().starts_with(b"LOFILE"));
        let downloaded = download(&json).await;
        downloaded.assert_ok().assert_download("acme.json");
        assert_eq!(downloaded.json()["organization"]["id"], acme.id);
    }

    // ...and a plain export as it's stored.
    let plain = acme.export().with_files().await.unwrap();
    let downloaded = download(&plain).await;
    downloaded.assert_ok().assert_download("acme.zip");
    assert_eq!(downloaded.bytes(), &local.get(&plain.path).await.unwrap());
}

/// An encrypted export changed by a byte or cut short doesn't download: changed in its header or
/// its first chunk, or not encrypted at all, it fails before the response starts; further on, the
/// response ends early, short of the zip's end, so the browser marks the download as failed.
#[laravel::test(app = common::create)]
async fn an_encrypted_export_changed_or_cut_short_doesnt_download(app: Application) {
    let local = storage::fake("local").unwrap();
    let World { taylor, acme, .. } = world().await;
    let photo: Vec<u8> = (0..300_000_u32).map(|i| (i % 251) as u8).collect();
    acme.storage().put("photo.jpg", photo).await.unwrap();
    let zip = acme.export().with_files().encrypted().await.unwrap();
    let sealed = local.get(&zip.path).await.unwrap().to_vec();
    let chunks = (sealed.len() - 39).div_ceil(65_552);
    assert!(chunks >= 5, "{chunks}");
    let flipped = |position: usize| {
        let mut changed = sealed.clone();
        changed[position] ^= 0x01;
        changed
    };
    let plain = acme.export().with_files().await.unwrap();
    let plain = local.get(&plain.path).await.unwrap().to_vec();
    let download = async || downloaded(&app, &taylor, "acme", &zip).await;

    // The header is 39 bytes, and each chunk 64 KiB and its 16-byte tag...
    for (what, changed) in [
        ("its version", flipped(6)),
        ("its salt", flipped(20)),
        ("its first chunk", flipped(39 + 100)),
        ("its first chunk's tag", flipped(39 + 65_536 + 15)),
        ("the header alone", sealed[..39].to_vec()),
        ("not encrypted", plain.clone()),
    ] {
        local.put(&zip.path, changed).await.unwrap();
        let failed = zip.download().await.map(drop).unwrap_err().to_string();
        assert!(failed.contains("doesn't decrypt"), "{what}: {failed}");
        download().await.assert_status(500);
    }
    for (what, changed) in [
        ("its third chunk", flipped(39 + 2 * 65_552 + 7)),
        ("its last byte", flipped(sealed.len() - 1)),
        ("a byte short", sealed[..sealed.len() - 1].to_vec()),
        (
            "its last chunk left out",
            sealed[..39 + (chunks - 1) * 65_552].to_vec(),
        ),
    ] {
        local.put(&zip.path, changed).await.unwrap();
        let downloaded = download().await;
        downloaded.assert_ok().assert_body_failed();
        assert!(downloaded.bytes().len() < plain.len(), "{what}");
    }
}

/// An encrypted export decrypts only as its organization's, at the path it was written to: kept
/// as another organization's, copied to another's directory or to another path, it fails, and in
/// a request of another organization's, it isn't sent.
#[laravel::test(app = common::create)]
async fn an_encrypted_export_downloads_only_as_its_organizations(app: Application) {
    let local = storage::fake("local").unwrap();
    let World {
        taylor,
        acme,
        globex,
    } = world().await;
    let zip = acme.export().with_files().encrypted().await.unwrap();
    let stored = local.get(&zip.path).await.unwrap();

    downloaded(&app, &taylor, "globex", &zip)
        .await
        .assert_forbidden();

    let globexs = zip
        .path
        .replacen(&acme.storage().path(""), &globex.storage().path(""), 1);
    let elsewhere = acme.storage().path("exports/elsewhere.zip");
    for (path, organization) in [
        (globexs, globex.id),
        (zip.path.clone(), globex.id),
        (elsewhere.clone(), acme.id),
        (format!("backups/{}", zip.path), acme.id),
    ] {
        local.put(&path, stored.clone()).await.unwrap();
        let mut file = serde_json::to_value(&zip).unwrap();
        file["path"] = json!(path);
        file["organization"] = json!(organization);
        let file: ExportFile = serde_json::from_value(file).unwrap();
        let failed = file.download().await.map(drop).unwrap_err().to_string();
        assert!(
            failed.contains("doesn't decrypt"),
            "{path} {organization}: {failed}"
        );
    }
    let failed = acme
        .storage()
        .encrypted()
        .get("exports/elsewhere.zip")
        .await
        .unwrap_err();
    assert!(failed.to_string().contains("doesn't decrypt"), "{failed}");
    // ...and one written outside the organization's files decrypts only there.
    let json = acme.export().encrypted().store("acme.json").await.unwrap();
    let copy = acme.storage().path("acme.json");
    local
        .put(&copy, local.get(&json.path).await.unwrap())
        .await
        .unwrap();
    let failed = acme
        .storage()
        .encrypted()
        .get("acme.json")
        .await
        .unwrap_err();
    assert!(failed.to_string().contains("doesn't decrypt"), "{failed}");
    assert!(json.download().await.is_ok());
}

/// A large encrypted export is written and downloaded a chunk at a time: the download's body comes
/// in chunks of 64 KiB at most, each decrypted as it's sent, and adds up to the whole zip.
#[laravel::test(app = common::create)]
async fn a_large_encrypted_export_downloads_a_chunk_at_a_time() {
    use laravel::http::IntoResponse;
    use laravel::stream::StreamExt;

    let local = storage::fake("local").unwrap();
    let World { acme, .. } = world().await;
    let video: Vec<u8> = (0..20_000_000_u32).map(|i| (i % 251) as u8).collect();
    acme.storage()
        .encrypted()
        .put("video.mp4", video.clone())
        .await
        .unwrap();

    let zip = acme.export().with_files().encrypted().await.unwrap();

    let response = zip.download().await.unwrap().into_response();
    assert_eq!(response.status(), 200);
    let mut body = response.into_http().into_body().into_data_stream();
    let (mut chunks, mut downloaded) = (0, Vec::new());
    while let Some(chunk) = body.next().await {
        let chunk = chunk.unwrap();
        assert!(chunk.len() <= 64 * 1024, "a chunk of {}", chunk.len());
        chunks += 1;
        downloaded.extend_from_slice(&chunk);
    }
    assert_eq!(chunks, downloaded.len().div_ceil(64 * 1024));
    let stored = usize::try_from(local.size(&zip.path).await.unwrap()).unwrap();
    assert_eq!(stored, downloaded.len() + 39 + 16 * chunks);
    let entries = unzipped(&downloaded);
    assert_eq!(
        hex::decode(entries["files/video.mp4"].as_str().unwrap()).unwrap(),
        video
    );
}

/// An export's zip is the organization's alone: a later export, of the organization or of another
/// that takes its slug after a rename, never replaces it at a URL signed already, and a purge
/// deletes it with the organization's files.
#[laravel::test(app = common::create)]
async fn an_export_zip_goes_with_its_organization() {
    let local = storage::fake("local").unwrap();
    let World { mut acme, .. } = world().await;
    let first = acme.export().with_files().await.unwrap();

    // Acme renames itself, and Mallory's new organization takes the slug it left...
    update!(acme { slug: "acme-corp" }).await.unwrap();
    let mallory = organization("Acme", &user("Mallory").await).await;
    assert_eq!(mallory.slug, "acme");
    let theirs = mallory.export().with_files().await.unwrap();
    let again = acme.export().with_files().await.unwrap();
    assert!(
        first.path != theirs.path && first.path != again.path,
        "{first:?} {theirs:?} {again:?}"
    );
    let json = |path: &str| {
        let path = path.to_owned();
        let local = local.clone();
        async move {
            let entries = unzipped(&local.get(&path).await.unwrap());
            let json = hex::decode(entries["export.json"].as_str().unwrap()).unwrap();
            serde_json::from_slice::<serde_json::Value>(&json).unwrap()["organization"]["id"]
                .clone()
        }
    };
    assert_eq!(json(&first.path).await, acme.id);
    assert_eq!(json(&theirs.path).await, mallory.id);
    // ...the earlier zip, among Acme's files, isn't in the next one...
    let entries = unzipped(&local.get(&again.path).await.unwrap());
    assert!(
        entries.keys().all(|name| !name.contains("exports/")),
        "{:?}",
        entries.keys()
    );

    // ...and a purge deletes them, and the JSON written to the disk too.
    let written = acme.export().disk("local").await.unwrap().path;
    acme.clone().purge().await.unwrap();
    for path in [&first.path, &again.path, &written] {
        assert!(!local.exists(path).await.unwrap(), "{path} is left");
    }
    assert!(local.exists(&theirs.path).await.unwrap());
}

#[flag]
pub fn new_billing(_organization: &Organization) -> bool {
    false
}

#[flag]
pub fn beta_editor(_project: &Project) -> bool {
    false
}

/// The feature flag values kept for these scopes, in the `database` store's table.
async fn flags(scopes: [String; 2]) -> u64 {
    laravel::db::table("features")
        .filter(laravel::db::col("scope").is_in(scopes))
        .count()
        .await
        .unwrap()
}

fn database_features() -> Application {
    common::configure()
        .with_env("FEATURE_STORE", "database")
        .create()
}

/// A purge deletes the organization's files on the default disk, and its and its projects'
/// feature flag values; another organization's stay.
#[laravel::test(app = database_features)]
async fn purge_deletes_the_organizations_files_and_feature_flags() {
    let local = storage::fake("local").unwrap();
    let World { acme, globex, .. } = world().await;
    // A file, and a flag for the organization and for its project, whose scopes it returns...
    let fill = async |organization: &Organization| {
        organization.storage().put("logo.png", "png").await.unwrap();
        organization.features().activate(new_billing).await.unwrap();
        let website = organization
            .execute(|| Project::scoped().first_or_fail())
            .await
            .unwrap();
        website.features().activate(beta_editor).await.unwrap();
        [
            organization.feature_key().to_string(),
            website.feature_key().to_string(),
        ]
    };
    let (ours, theirs) = (fill(&acme).await, fill(&globex).await);
    assert_eq!(flags(ours.clone()).await, 2);

    acme.clone().purge().await.unwrap();

    local.assert_missing(&acme.storage().path("logo.png")).await;
    local
        .assert_exists(&globex.storage().path("logo.png"))
        .await;
    assert_eq!(flags(ours).await, 0);
    assert_eq!(flags(theirs).await, 2);
}

/// An application that keeps feature flags in the `database` store, the default, but never made
/// the store's table, as a `laravel new` one that uses no flags.
fn features_without_their_table() -> Application {
    common::configure()
        .with_envs([
            ("FEATURE_STORE", "database"),
            ("DB_FEATURE_TABLE", "features_never_migrated"),
        ])
        .create()
}

/// Without the flags' table, there are no flag values to delete: the purge goes on.
#[laravel::test(app = features_without_their_table)]
async fn a_purge_needs_no_feature_flags_table() {
    storage::fake("local").unwrap();
    let World { acme, globex, .. } = world().await;

    acme.clone().purge().await.unwrap();

    assert!(Organization::find(acme.id).await.unwrap().is_none());
    assert_eq!(rows_of(&globex).await, [1, 1, 1, 2]);
}

/// The application in a directory of the test's own, whose real `local` disk,
/// `storage/app/private` there, has a development organization's files, as an application's
/// checkout has them.
fn beside_development_files() -> Application {
    let base = std::env::temp_dir().join(format!(
        "laravel-organization-development-{}",
        laravel::str::random(8)
    ));
    common::configure()
        .with_env("APP_BASE_PATH", base.to_string_lossy())
        .create()
}

/// A test's organizations are numbered from 1, as the development database's are, so a test that
/// reaches an organization's files on a disk it didn't fake fails, naming the fake, rather than
/// read, zip or purge the development organization's with the same key.
#[laravel::test(app = beside_development_files)]
async fn a_test_reaches_no_organizations_files_on_a_disk_it_didnt_fake() {
    let base = laravel::config().app.base_path.clone();
    let acme = organization("Acme", &user("Taylor").await).await;
    let theirs = base.join(format!(
        "storage/app/private/organizations/{}/letter.pdf",
        acme.id
    ));
    std::fs::create_dir_all(theirs.parent().unwrap()).unwrap();
    std::fs::write(&theirs, "the development organization's").unwrap();

    let refusals = [
        acme.clone().purge().await.unwrap_err(),
        acme.storage()
            .get("letter.pdf")
            .await
            .map(drop)
            .unwrap_err(),
        acme.export().with_files().await.map(drop).unwrap_err(),
        acme.export().disk("public").await.map(drop).unwrap_err(),
    ];

    let left = std::fs::read(&theirs);
    std::fs::remove_dir_all(&base).unwrap();
    for refused in refusals {
        assert!(
            refused.to_string().contains("laravel::storage::fake(\""),
            "{refused}"
        );
    }
    assert_eq!(left.unwrap(), b"the development organization's");
    assert!(Organization::find(acme.id).await.unwrap().is_some());
}

/// An export decrypts the columns it's told the organization's key encrypted, in the JSON and in
/// the zip's, so its owner reads what only the organization could; a value the key didn't encrypt
/// fails it, naming the column.
#[laravel::test(app = common::create)]
async fn an_export_may_decrypt_what_the_organizations_key_encrypted() {
    let local = storage::fake("local").unwrap();
    let taylor = user("Taylor").await;
    let acme = organization("Acme", &taylor).await;
    let globex = organization("Globex", &taylor).await;
    let sealed = acme
        .encrypter()
        .await
        .unwrap()
        .encrypt_string("Dear parents")
        .unwrap();
    acme.execute(|| {
        create!(Invoice {
            number: sealed.clone()
        })
    })
    .await
    .unwrap();
    globex
        .execute(|| create!(Invoice { number: "1001" }))
        .await
        .unwrap();
    let numbers = |export: &serde_json::Value| -> Vec<serde_json::Value> {
        let invoices = export["invoices"].as_array().unwrap();
        invoices
            .iter()
            .map(|invoice| invoice["number"].clone())
            .collect()
    };

    assert_eq!(numbers(&acme.export().await.unwrap()), [json!(sealed)]);
    let export = acme.export().decrypting(Invoice::number).await.unwrap();
    assert_eq!(numbers(&export), [json!("Dear parents")]);
    let zip = acme
        .export()
        .decrypting(Invoice::number)
        .with_files()
        .await
        .unwrap();
    let entries = unzipped(&local.get(&zip.path).await.unwrap());
    let json = hex::decode(entries["export.json"].as_str().unwrap()).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(numbers(&json), [json!("Dear parents")]);

    let failed = globex
        .export()
        .decrypting(Invoice::number)
        .await
        .unwrap_err();
    assert!(failed.to_string().contains("`invoices.number`"), "{failed}");
}
