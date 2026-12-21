# Changelog

## Unreleased

For `laravel-rust` 0.4.0: short invitation codes, strict row-level security, a key for each organization, exports with files, and bearer-token APIs in the README. Row-level security changed for applications that turned it on, on PostgreSQL: read Upgrading, below, before you update. Two migrations.

- `acme.invite_code().as_role(..).metadata(json).expires_in(..).create()` makes a short code, as `PARK-4821`, that whoever types it may accept once, with no address to match: four letters without `I` and `O`, a dash and four digits. `Invitation::find_by_code(&request, code)` and `find_by_code_or_fail` find it in any case, with or without the dash or spaces. Like a token, it's kept as a SHA-256 and shown once, as `plain_text_token`, `revoke()` withdraws it, and `find_by_token` never finds one, so the token lookup can't be used to guess codes.
- Every code lookup counts against the request's user's limit and its address's, 10 and 50 an hour, and past either one is the framework's `429` `TooManyAttempts`, on every server with a shared cache store. The provider's `.invitation_code_limits(per_user, per_ip)` changes them.
- Every kind of invitation takes `.metadata(json)`, kept in the new `invitations.metadata` column, and the new `invitations.kind` column, `InvitationKind::Email`, `Link` or `Code`, tells them apart.
- Row-level security is strict: `rls::enable`'s policy shows no row, and lets none in, when no organization is set, where it let every row through. `rls::bypass(|| work)` runs code across organizations, as a scheduled command, a job without `InOrganization`, a seeder or a data migration, past the policies and the guard, in a transaction, or a savepoint of the one it's in, that sets `laravel_organization.bypass`; an `execute` inside it is held to its organization again. On MySQL and SQLite it's `without_organization_scope`.
- The purge and the export set the organization they're for, so with row-level security they reach its rows, and no one else's, with nothing set around them, as the daily `organization:purge` runs.
- `organization.encrypter()` is the framework's `Encrypter` with a key of the organization's own, AES-256-GCM, made the first time it's asked for and the same on every server at once, kept in the new central `organization_keys` table encrypted with `APP_KEY`, and deleted with the organization, so a purge leaves what it encrypted unreadable. A backup taken before the purge still holds the key: the README says how long that lasts.
- `acme.export().with_files()` writes a zip of `export.json` and the organization's files on the default disk, under `files/`, to `exports/{slug}.zip`, or `.store(path)` on `.disk(name)`, streaming each file into it a chunk at a time, and returns an `ExportArchive`, whose `temporary_url(expiration)` is a signed download of it. `OrganizationExported` carries the zip's disk and path.
- The README's Current organization section shows an API behind a bearer-token `RequestGuard`, with the `X-Organization` header naming the organization, and a test pins it down: the guard's user must be a member, and a request with no header and no session is a `404`.

### Upgrading

For every application:

- **Run `laravel migrate`.** It adds `kind` and `metadata` to `invitations`, marking each existing invitation with an address `email` and the rest `link`, and creates `organization_keys`.
- **`is_link()` is true for links alone.** It was true for any invitation without an address, which a code is too. Code that told links from email invitations by `email.is_none()` reads `kind` instead.
- **`MemberInvited` is dispatched for codes too**, with no `email`, as for a link: a listener that emails `invitation.email` skips `None`.
- **Keep `APP_KEY`.** Once an organization has a key, rotate `APP_KEY` with the old one in `APP_PREVIOUS_KEYS`, and keep it there: it decrypts the organizations' keys, and without it what they encrypted is lost.

With `row_level_security()`, on PostgreSQL:

- **Re-run `rls::enable` for each table you protect**, in a new migration, which replaces the policy with the strict one. `grep -rn "rls::enable" database/migrations` lists the tables; one call each:

  ```rust
  // database/migrations/2026_12_22_000000_strict_row_level_security.rs
  pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
      laravel_organization::rls::enable(tx, "invoices").await?;
      laravel_organization::rls::enable(tx, "tasks").await
  }
  ```

  Until it runs, the old policy stays, and lets every row through with no organization set, as before. Requests behind `IdentifyOrganization`, jobs with `InOrganization`, `execute`, the purge and the export are unchanged either way.
- **Wrap code across organizations in `rls::bypass`**, or it reads no row of a protected table and can't write one. It's code that runs outside a request, a job with `InOrganization` and `execute`, and reaches a protected table:
  - `grep -rn "without_organization_scope" src database` finds most of it: each one in a command, a scheduled task, a job without `InOrganization`, a seeder or a migration becomes `rls::bypass(|| ..)`, which turns the guard off too. One inside a request stays, as the request's organization is set.
  - A command, a scheduled task or a job without `InOrganization` that compares `organization_id` itself, as `Invoice::query().filter(Invoice::organization_id.eq(id))` or raw SQL through `db::query!`, which the guard lets through, runs inside `organization.execute(..)` for one organization, or `rls::bypass` for several.
  - A seeder that makes several organizations' rows, and a migration that changes a protected table's rows, run them inside `rls::bypass`. A migration's DDL needs nothing.
  - Then run the commands, the scheduler's tasks and the tests on PostgreSQL as the application's role, not a superuser: a read that comes back empty, or a write refused with "new row violates row-level security policy", is one left.
- Superusers and roles with `BYPASSRLS` still see every row, so a role that migrates or backs up the database as one needs no change.

## 0.3.0

Released on 2026-12-20, for `laravel-rust` 0.4.0.

For 0.3.0, for `laravel-rust` 0.4.0: a database for each organization, ready for production, on several servers, as stancl/tenancy's multi-database mode is used. Some behavior changed for applications with `DatabasePerOrganization`, and one type changed shape for every application: read Upgrading, below, before you update. An application with the default shared database that names `IdentifyOrganization` only as a value sees no change. No migrations.

- Each organization's database is named `{database}_organization{id}`, where it was `{database}_{id}`, the name of one of the copies that the framework's `refresh_database` gives each test, so a test's organization took another test's copy, and a `cargo test` on the development database's URL rebuilt the development organizations' databases as copies.
- In a test that refreshes the database, each organization's database is named after the test's copy, `{copy}_organization{id}`, whatever `.database(..)` names, so tests at once each get their own, made from the copy's server, so the database the test names needn't exist; the next test on the same copy drops the databases the last one left, but those of organizations a `seed_once` seeder made.
- `DatabasePerOrganization::new().pool(|pool| ..)` sizes each organization's connection pool, which starts at 1 connection closed after 60 seconds unused, and a server warns when it starts if its central pool and a pool for every organization could pass the database's `max_connections`, on PostgreSQL and MySQL.
- A reader or writer of the central connection given by URL, as `DB_WRITE_URL` or a URL in `DB_READ_HOSTS`, is pointed at each organization's database too, where an organization's writes or reads through it went to the central database.
- The framework's database stores that name no connection, the cache and its locks, the queue, failed jobs, batches, feature flags, workflows and database sessions, use the central connection inside an organization's request too, so locks, seats, `on_one_runner`, jobs and flags are shared across organizations and servers.
- `row_level_security()` with `DatabasePerOrganization` stops the application from booting, with a message that says to remove it.
- `organization:migrate` on several servers at once, as every pod of a deploy runs it, takes turns for each organization's database, where two runs at once failed about half the time on `create database` or on a table the other made. The lock is on the central database, PostgreSQL's advisory lock or MySQL's `GET_LOCK`, named after the organization's database, or on SQLite a `.lock` file beside the organization's file, and the listener that makes a new organization's database takes it too.
- `organization:migrate` goes on past an organization that fails, then names each one that failed and why, and exits non-zero.
- `organization:migrate --parallel 4` migrates four organizations at a time, and `--seed` runs each one's seeder after its migrations.
- `DatabasePerOrganization::new().seeder(tenant)` takes a `#[seeder]` function, which runs as the organization, in a transaction on its database, after a new organization's migrations and with `organization:migrate --seed`. `Isolation` gains `seed`, which does nothing by default.
- Queue workers register every organization's connection when they start and again every minute, the `laravel-organization:connections` tick, so a worker can read a job's model again from an organization it never served; a job carrying a model of an organization created in the last minute can still fail on another worker, so jobs carry keys.
- `#[in_organization_database]`, above `#[model]` and in the prelude, keeps a plain model's table to each organization's database. With `DatabasePerOrganization`, a query of such a table, or of a scoped model's, fails on another database: on the central one outside any organization with `NoCurrentOrganization` (`JobNotInOrganization` in a job dispatched inside one), and inside an organization, in `central` or on another organization's database, with the new `Error::NotInOrganizationDatabase { table }`, a 500. So a job without `InOrganization` or a command without `execute` fails rather than read a central table of the same name. A connection made with `db::manager().connect(..)`, as migrations run on, and `without_organization_scope` get through; with a shared database it does nothing.
- With `DatabasePerOrganization`, an organization's table named as the user model's, one of the package's, or one of the framework's database stores that the application uses, as the queue's `jobs`, `sessions` or the cache's `cache`, stops the application from booting, as the guard tells their queries apart by table alone, naming the variable that renames the store's, as `DB_QUEUE_TABLE`.
- With `DatabasePerOrganization`, an organization's export has every row of each `#[in_organization_database]` model's table in its database too.
- With `DatabasePerOrganization`, an export reads a project model's table on the central database, as one kept or left there from a shared database, for the organization's projects' rows, where it took every organization's.
- `IdentifyOrganization::guests()`, for routes before sign-in, as the login form, SSO and metadata: it finds the organization by its domain, subdomain, path or header, not the session's, asks for no user or membership, and makes it current, on its database, as for members, with a project only when the route's `{project}` names it, not the `X-Project` header. No name, an unknown or a trashed organization is a `404`, and a suspended one the `403` `Suspended`.
- `ScopeSession`, after either `IdentifyOrganization`, binds the session to the organization of the first request through it, and refuses a session bound to another with the new `403` `Error::SessionOfAnotherOrganization`, as stancl's `ScopeSessions` does, for members kept in each organization's database. The README shows their model, on a table other than `users`, and their guard, a `RequestGuard` that reads the member's key the session keeps for the current organization, so a route that lacks `ScopeSession` still signs no member of another organization in.
- `central` is in the prelude.
- Messages that pointed the wrong way with a database each: `NoCurrentOrganization` says to read every organization's rows in each one's `execute` there, not with `without_organization_scope()`; `NotInOrganizationDatabase` names `make_current()`, which doesn't switch databases, and says to run the code in `execute`; `SessionOfAnotherOrganization` says "Sign out, then sign in here.", as the sign-in route refuses the session too; and `organization:migrate` says "1 migration".
- The guard finds a scoped model's table whose name has capitals, as `#[model(table = "Ledgers")]`, which it missed: in a shared database such a table's reads without the scope and inserts without hooks got through, and with a database each, its queries on the central database.

### Upgrading

For every application:

- **Move to `laravel-rust` 0.4.0**, which this release requires, with the v0.4.0 section of its upgrade guide; laravel-organization 0.2 stays on 0.3. A `RequestGuard` of your own, as the README's for members, takes `request: &mut Request`. Nothing of this package's own API changed for it.
- **`IdentifyOrganization` is a struct with private fields**, and a constant of the same name, as `InOrganization` became in 0.2, so `IdentifyOrganization` as a value, in `route.middleware((Authenticate, IdentifyOrganization))`, works as before. Code that names it as a unit struct's pattern or literal, as `IdentifyOrganization {}`, uses the constant, `IdentifyOrganization`, instead. A rustdoc link to it says `struct@IdentifyOrganization`, as the constant makes the bare name ambiguous.
- **A scoped model whose table's name has capitals is guarded now**: its queries without the scope fail with `UnscopedQuery`, and its inserts without hooks with `UnscopedInsert`, where they reached every organization's rows. Scope them as any other's.
- **An `Isolation` of your own** gains `seed`, which does nothing unless you write it; one that wraps `DatabasePerOrganization` delegates `seed` to it, or the wrapper's organizations aren't seeded.

With `DatabasePerOrganization`:

- **Remove `row_level_security()`**: the application no longer boots with both, since each organization's database holds its rows alone.
- **Organizations' databases have new names**, `{database}_organization{id}`: 0.2's, `{database}_{id}`, are the names of the framework's test copies, which `refresh_database` rebuilds when the tests use the same database name. Before you update, rename each one, as `alter database "app_7" rename to "app_organization7"` on PostgreSQL (MySQL can't rename one: dump it into the new name), or keep 0.2's names with `.database(|organization| format!("app_{}", organization.id))`, your central database's name in place of `app`, and give the tests a database of their own, as `app_test`. Otherwise each organization gets a new, empty database. In tests, organizations' databases are named after the test's copy whatever `.database(..)` says, so a test that asserts a name of yours sees `{copy}_organization{id}`.
- **Rename an organization's table that shares its name with the user model's, the package's, or a framework store's**, as a model of each organization's members on `users`, or of job postings on `jobs` with the database queue, would: the application doesn't boot with one. Rename it with `#[model(table = "..")]` and a migration of each organization's database, which `organization:migrate` runs, or rename the central one, a store's with the variable the message names.
- **Scoped models' tables stay on each organization's database.** A query of a scoped model's table on the central database, as a command's without `execute` or a job's without `InOrganization`, now fails with `NoCurrentOrganization` or `JobNotInOrganization` where it ran on the central database, and one inside `central(..)`, or on another organization's database, fails with `NotInOrganizationDatabase`. Run it inside `organization.execute(..)`, give the job `InOrganization`, and read a model again in the organization that writes it; code that means to reach the central table runs inside `without_organization_scope`. Mark the plain models of each organization's database `#[in_organization_database]` to keep them there too.
- **Organizations' pools are small.** Each organization's pool has 1 connection, closed after 60 seconds unused, where it copied the central pool's size, 10 or `DB_MAX_CONNECTIONS`, so tens of organizations on a few servers no longer run PostgreSQL's 100 connections out. Requests to one organization on one server take turns on it: give an organization with long transactions or many requests at once more, as `.pool(|pool| pool.max_connections(3))`, keeping `servers × (central pool + each organization's pool × organizations a server serves at once)` under `max_connections`.
- **The database stores are central.** Inside an organization's request, `execute` or job, a store that names no connection now uses the central database, where it used the organization's. A store whose connection you named keeps it. Their keys are every organization's, so a value one organization's request caches with `laravel::cache`, another's reads, where a cache table in each organization's database kept them apart: cache an organization's own values with `laravel_organization::cache()?`, under its keys. To keep one in each organization's database, set its connection back to `None` in `with_config`. Variables that pinned them to the central connection by hand, as `DB_QUEUE_CONNECTION`, are no longer needed.
- **`organization:migrate` finishes the others when one fails.** It stopped at the first organization that failed; now it migrates the rest, then exits non-zero naming each that failed. A deploy script that relied on it stopping there sees the same exit code, with more organizations migrated. Its lock needs nothing set up, so you may now run it on every server of a deploy; on SQLite it leaves a `.lock` file beside each organization's file, removed with it on purge.
- **A job that carries a model** of an organization created in the last minute can still fail on a worker of another server: carry the key and read the model in `handle`.
- **An export** of an organization has a key for each `#[in_organization_database]` model's table: code that reads the export's keys sees them.

## 0.2.2

Released on 2026-12-12, for `laravel-rust` 0.3.0. Fixes only, with the same API.

### Upgrading

This release adds no migrations. `InvitationMail.expires_on` now gives the time with the date, in UTC, as `2026-12-16 14:30 UTC` where it was `2026-12-16`, so a mail template that formats it should expect both. Accepting an invitation to a suspended organization now fails with `Suspended`, and creating a project in a trashed or suspended one fails with `OrganizationNotFound` or `Suspended`. Before you take a role out of `OrganizationServiceProvider::roles`, move the rows that keep it to another role, as the README's Roles section shows.

- A membership whose role the configuration no longer lists still loads, so the member list, `role_in` and the rest no longer fail on it: the role ranks below every listed one and has no permissions, and the first such row logs a warning. An invitation or a domain's auto-join role left with it fails with `UnknownRole` when it would make someone a member.
- The default `find_by_email` finds an address stored with capitals on every database, as MySQL already did, so an invitation to one finds its user, and a member stored with capitals can't be invited again.
- Accepting an invitation to a suspended organization fails with `Suspended`.
- Creating a project in a trashed organization fails with `OrganizationNotFound`, and in a suspended one with `Suspended`.
- `InvitationMail.expires_on` says the time an invitation expires, in UTC, not only the day.
- Giving a member a project role, or adding one domain, from two servers at once succeeds for both, where the later one failed with the database's unique violation.
- Inviting by email reads whether the address is invited and how many are pending, where it loaded every pending invitation: with 10,000 pending, 0.9 ms where it took 7.2 on SQLite.
- Members joining one organization at once look for their turn every 25 ms, not every quarter second, so 300 at once all join where only 40 of 100 did before the rest timed out with `LockTimeout`.
- A domain checked twice at once, by a user and the daily check, dispatches `DomainVerified` or `DomainUnverified` once, from the check that changed it.
- `organization:verify-domains` looks up eight domains at a time, so 40 lookups of a tenth of a second take 0.6 s where they took 4.2.
- The `Domain` and `Subdomain` resolvers find a host given with capitals.
- Documented: two servers creating one name at once can both pick one slug, and the later insert fails with the database's unique violation, which a retry gets past; and roles and permissions don't look at whether an organization is trashed or suspended.

## 0.2.1

Released on 2026-12-12, for `laravel-rust` 0.3.0. Fixes only, with the same API.

### Upgrading

Set `laravel-organization = "0.2"` (or `"0.2.1"`) and update. This release adds no migrations, so there is nothing to run with `laravel migrate`. One new error to handle: `Error::OwnershipChanged`, a `409`, which `transfer_ownership` returns when the organization's owner changed since the copy it was called on was read; reload the organization and try again. A transfer whose heir was removed meanwhile now fails with `NotAMember`.

- `transfer_ownership` checks, inside its transaction, that the organization's owner and the heir's membership are still as it read them, and rolls back otherwise: a copy from before another transfer fails with the new `Error::OwnershipChanged`, a `409`, where it took the organization from its new owner, and a transfer whose heir was removed meanwhile fails with `NotAMember`, where it made the removed member the owner and left the former owner with no role. The model takes the new owner only once the transfer commits.
- Removing a member with a copy of the organization from before a transfer never removes its new owner.
- Deleting a user trashes the organizations they own and removes their memberships all at once, then dispatches the `OrganizationTrashed` events: a failure, of the database or of a listener, no longer leaves the organizations trashed and the memberships in place.
- `members()` takes time in proportion to the members, not their square: 10,001 take about 45 ms where they took 145.
- `members().with_users()` reads the users 10,000 at a time, so an organization with more members than a statement binds, 32,766 on SQLite and 65,535 on PostgreSQL and MySQL, lists them instead of failing.
- `RequireRole` and `RequirePermission` take the role `IdentifyOrganization` found, so they add no queries.
- The session resolver reads the user's organizations by the owner and membership indexes, not every organization.
- Deleting a project removes its members' overrides by the memberships' organization index, not a scan of every membership.

## 0.2.0

Released on 2026-12-10, for `laravel-rust` 0.3.0. Some behavior changed: read Upgrading, below, before you update.

- Added the packages.atomesh.io page as the crate's homepage on crates.io.
- `settings_mut().set(..)` and `.forget(..)` change the settings as the database has them, with the row locked, in a transaction, so two requests that set different keys at once, on any servers, keep both. The model is then the row as saved.
- With `row_level_security()`, each attempt of a job with `InOrganization`, and `Organization::execute` and `Project::execute`'s work, run in a transaction that sets the organization for PostgreSQL's policies, as requests do. A failed one rolls back, and an `execute` inside another, or inside a request, puts the outer organization back when it ends.
- `InOrganization.delete_when_missing()` deletes a job whose organization or project is trashed or deleted, as Laravel's `$deleteWhenMissingModels` does, and `InOrganization.release_when_suspended(delay)` puts one back on the queue while its organization is suspended. Failing for good stays the default.
- `purge()` also deletes the organization's files on the default disk, and its and its projects' feature flag values in the `database` store.
- Deleting a user trashes the organizations they own, their personal one too, as Jetstream's `DeleteUser` deletes their teams, with an `OrganizationTrashed` event each. Their memberships of other organizations are removed, as before.
- Permissions per role, as Jetstream's: `OrganizationServiceProvider::permissions(role, [..])` lists what members with a role may do, as `invoices:update`, with `*` for any one part and, last, for the rest (`invoices:*`, `*:create`, `*`). `user.has_permission_in(&tenant, "invoices:update")` checks it by the user's role there, a project's override or inherited role too, so a policy can ask for a permission, and `user.permissions_in(&tenant)` lists them. The owner has every permission; without a list, no other role has any.
- `RequireRole(Role::Admin)` and `RequirePermission("invoices:update")`, route middleware as spatie's `role:` and `permission:`, go after `IdentifyOrganization` and refuse a member without the role, or a higher one, or the permission, in the current project, else the organization, with a `403` that names it (`MissingRole`, `MissingPermission`).
- A plan's `projects` limit holds when servers create or restore projects at once. Each project not trashed takes a place in the plan, in the new `projects.plan_slot` column, unique in its organization, and claims it in the new `project_plan_slots` table before the project is written, so of creates or restores at once for the last place one gets it and the others fail with `PlanLimitReached`, a `403`, never at the database, so a request's transaction with `row_level_security()` goes on. A create that fails after its claim, as one whose slug is taken, holds its place for a minute. Trashing a project, with `trash()` or `update!`, frees its place, and bringing one back with `update!` checks the plan as `restore()` does.
- Refusals that reach end users say what they can do, in plain words: `PlanLimitReached` says "The free plan allows no more projects: its limit is 1. Remove one, or upgrade the plan." instead of naming `PlanProvider`, and so do `SeatLimitReached`, `Unauthenticated`, `CrossTenantWrite`, `OwnerCannotChange`, `OwnerIsTransferred`, `NotInOrganization`, `AlreadyImpersonating` and the domain errors. What the developer can do is in the error's `Debug`, in the log at `debug` when the refusal is rendered, and in the variant's rustdoc.
- `MissingRole` and `MissingPermission` say whom to ask: "Ask its owner or an admin", or "Ask its owner" for a permission no role but the owner has (`MissingPermission`'s new `owner_only`). `NotAMember` and `CannotJoin` say the same.
- `NoOrganizationNamed` no longer says "or switch to one first", which never helped: with a session, the session's resolver finds an organization unless the user belongs to none.
- A `Role` form field that gets an unknown role or `owner` fails with Laravel's "The selected role is invalid." instead of "The role field is invalid."; the field's `invalid = ".."` can list the roles.
- `Project::scoped()` leaves trashed projects out, as Laravel's soft deletes do. `Project::with_trashed()` and `Project::only_trashed()` read them, as for a route that restores one.
- Documented: a restore route for a trashed project; that a role's permissions have no exclusions; that `row_level_security()` covers jobs and `execute`; that `release_when_suspended` needs a job with `retry_for` or `tries`; that deleting a user takes `user.delete()` or `User::destroy(..)`, not a query delete; a policy that reads the current organization; and the `features` table the `database` flag store needs.

### Upgrading

Set `laravel-organization = "0.2"`, run `laravel migrate`, then check each change below.

- **Run `migrate` for the plan's places.** With projects on, the default (`ORGANIZATION_PROJECTS=true`), two migrations run: `0001_01_02_000010_add_plan_slot_to_projects` adds the `projects.plan_slot` column and its unique `(organization_id, plan_slot)` index, and `0001_01_02_000011_create_project_plan_slots_table` adds the `project_plan_slots` table, where creates and restores claim their places. Both are additive: projects from before get no place and count toward the limit all the same, so nothing needs filling in. `Project` gains the `plan_slot` field, so a `Project { .. }` written out by hand names it, as `plan_slot: None`.
- **A plan's `projects` limit holds when creates and restores race.** Of those at once for the last place, one gets it and the others fail with `PlanLimitReached`, a `403`, where before they could all get through. A restore with `update!(project { deleted_at: None })` now checks the plan as `restore()` does, and can fail the same way, and a trash with `update!` frees the place. A create that fails after its claim, as one whose slug is taken, holds its place for a minute. Handle `PlanLimitReached` where you create or restore projects, as for any refusal.
- **`Project::scoped()` leaves trashed projects out.** Code that listed or found trashed projects with it reads them with `Project::with_trashed()` or `Project::only_trashed()`.
- **Refusals have new messages.** A test or client that compared a refusal's message, such as `PlanLimitReached`'s or `NoOrganizationNamed`'s, compares the new one, or better, the error: `error.downcast_ref::<laravel_organization::Error>()`. The developer's hint the message carried is in the error's `Debug`, and the package's `Error` now debug-prints as its message and that hint, not as its variant and fields. A `Role` form field's error is "The selected role is invalid." instead of "The role field is invalid."; give the field `invalid = ".."` to word your own.
- **Purging deletes files and flag values, and needs the `features` table.** `purge()` and the daily `organization:purge` now delete `organizations/{id}/` on the default disk, and the organization's and its projects' rows in the `database` feature store's table. With that store, the default `FEATURE_STORE`, an application without the framework's `features` table, as a new `laravel new` app is, adds it, a migration whose body is `laravel::feature::table!();`, else every purge fails before it deletes anything. An `OrganizationPurged` listener that deleted those files can go; keep one for files on other disks.
- **Deleting a user trashes what they own.** Before, it removed only their memberships, and their organizations were left with an `owner_id` that named nobody. Now each organization they own is trashed and purged after `ORGANIZATION_PURGE_AFTER_DAYS`, unless it's restored first. Move ownership with `transfer_ownership` before deleting a user whose organizations should stay. It takes `user.delete()` or `User::destroy(..)`: a query delete runs no model events, and leaves the organizations as they were.
- **Row-level security covers jobs and `execute`.** With `row_level_security()` on PostgreSQL, a job with `InOrganization` and `execute`'s work now hold a connection in a transaction while they run, roll back when they fail, and see only their organization's rows in the tables `rls::enable` secured, as requests do, inside `without_organization_scope` too. Allow the pool a connection for each such job and `execute` running at once; run code that reads across organizations in a job without `InOrganization`; and inside a request, run `execute`s one at a time, since two at once, as `join!` runs them, are savepoints of one transaction and one fails.
- **Settings are changed as the database has them.** `settings_mut().set(..)` and `.forget(..)` now lock the row in a transaction and leave the model as the row they saved, so save any other change to the model first, or it's dropped from it. `forget` of a key that isn't there still touches `updated_at`.

## 0.1.0

- First release, for `laravel-rust` 0.3.0: organizations with projects, members with roles that projects inherit, email invitations and invitation links, and `IdentifyOrganization`, which makes a request's organization current from its domain, subdomain, path, header or session.
- Models marked `#[belongs_to_organization]` or `#[belongs_to_project]` read and write the current tenant's rows, and a query that forgets the scope, such as `Invoice::all()`, fails with `UnscopedQuery` instead of returning another organization's rows. Queued jobs run in their organization through `InOrganization`.
- Around them: tenant-aware validation rules, settings and feature flags, plans with seats and limits, suspension, purging and export, a scoped cache, files, broadcast channels and log context, impersonation with an audit log, custom domains verified by DNS, joining by email domain, PostgreSQL row-level security, and a database for each organization.
