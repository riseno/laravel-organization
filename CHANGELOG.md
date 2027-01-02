# Changelog

## Unreleased

- `MemberGuard<M>`, the members' request guard, is public, for code that takes a guard, as `Authenticate::via::<MemberGuard<Member>>()` or an admin panel's.

## 0.6.1

Released on 2026-12-28.

No migrations.

- `MemberAuth::attempt` throttles failed logins, as the framework's `Auth::attempt` does since `laravel-rust` 0.6, with its rate limiter: five a minute for a login, whatever its case, accents, whitespace and invisible characters, from one client network, then "Too many login attempts." on the login field with a `429`, after the framework's `LoginThrottled` event. A right password clears the count. Each organization counts its own, apart from `Auth`'s. With row-level security, a failed or refused attempt commits the request's transaction, so a `database` cache store keeps the counts, this one and a route `Throttle`'s, and a `LoginThrottled` listener's writes stand.
- `auth.attempt(..).throttle(limit)` sets another limit, and `.without_throttling()` turns it off. `attempt` returns a `PendingMemberAttempt`, a future, so code written for 0.6.0 compiles as it did.

### Fixes

- A slug another create or rename took between the form's `unique` rule and the write was a `500` with the database's unique violation. An organization's or a project's is now the rule's own answer, "The slug has already been taken." on `slug`: a `422` for a JSON client, and back to the form for a browser. The error is still logged, and outside a request the write fails with the database's error, as before.

The framework's `Auth::attempt` and `Throttle` middleware lose their counts behind `IdentifyOrganization`, with row-level security and a `database` cache store, so they don't refuse: call `rls::commit_even_on_error()` first in such a handler, as the README shows. The package doesn't change them.

### Upgrading

- A members' login now answers "Too many login attempts." with a `429` where it didn't before, so a test that fails more than five logins a minute sees it.
- Keep a `Throttle` middleware on the members' login route. The new limit counts each login apart, so it doesn't stop one address trying a password against every email; the route's does, by address across all logins. Make it looser than five a minute if many people share an address, as `Throttle::per_minute(30)`.
- A `LoginThrottled` listener now gets members' logins too. The event doesn't say which organization, so one that looks up a user of the application by `login` could reach the wrong person: check `Organization::current()`.
- `attempt` now uses the cache store: with Redis unreachable or the `cache` table missing, a members' login is a `500`.
- Logins are counted by `request.ip()`'s network, which reads forwarded headers only from the application's trusted proxies: behind a load balancer that isn't one, every client counts as one address.
- With row-level security, a failed member login commits what the request wrote before it.

## 0.6.0

Released on 2026-12-27, for `laravel-rust` 0.7.0.

For `laravel-rust` 0.7.0, skipping 0.6. 0.5.x stays the line for `laravel-rust` 0.5.0. No migrations, and the package's API is unchanged: it built on 0.7.0 as it was.

- Requires `laravel-rust` 0.7.0, with `laravel-rust-core` and `laravel-rust-database` at `=0.7.0` too.
- `MemberAuth::attempt` doesn't throttle logins, as before, though the framework's `Auth` does since `laravel-rust` 0.6. The README says to put a `Throttle` on the members' login route.

### Upgrading

Move the application to `laravel-rust` 0.7.0 with its upgrade guide, its 0.6.0 section first, and set `laravel-organization = "0.6"`.

**API clients on laravel-sanctum** have to wait: it has no release for `laravel-rust` 0.7 yet. Since 0.6 a `User` that derives `Authenticatable` has a `token_can` of its own, so once it does, a call of `user.token_can(..)` with `HasApiTokens` in scope is ambiguous: write `HasApiTokens::token_can(&user, ..)`.

## 0.5.4

Released on 2026-12-27, for `laravel-rust` 0.5.0.

A patch release. No migrations.

- The TXT record that verifies a custom domain can carry your application's name instead of this package's: `OrganizationServiceProvider::verification_record("_acme-verify", "acme-verification=")`, or `ORGANIZATION_VERIFICATION_RECORD` and `ORGANIZATION_VERIFICATION_PREFIX`, which override it. The defaults are as before.
- A record under the default name and prefix still verifies a domain, so renaming leaves domains verified or pending under the defaults working. A change from one name of your own to another isn't remembered: a domain pending under the old one stays pending until the new record is published, and a verified one is unverified by the next daily check unless it has been by then.

### Upgrading

Nothing to change. `OrganizationConfig` gains two fields, `verification_record` and `verification_prefix`, which breaks only a struct literal of it.

## 0.5.3

Released on 2026-12-25, for `laravel-rust` 0.5.0.

No migrations.

- `rls::commit_even_on_error()` commits a request's row-level security transaction even if the request then ends in an error, for a write that must stand whatever the handler does next: a sign-in link claimed so it works once, a replay row, a lockout counter. All the request's writes stay, in its organization and on its one connection, as a code lookup's count already did; a panic still rolls them back. Only the package's code lookups could do this before (laravel-sso's security review, finding 10).
- `InvitationMail.inviter` is the `name` of the user `invited_by` named, and the email says "Taylor invited you to join Acme as admin.", or "You've been invited to join Acme as admin." without one.
- `OrganizationSlug`, a validation rule, refuses the slugs an organization or project refuses with `InvalidSlug`, so a form says so before the create: `#[validate(required, OrganizationSlug, unique(Organization::slug))]`, or `Rule::custom(OrganizationSlug)` in a `rules` function.
- `user.current_organization()` is the organization the session keeps, as `IdentifyOrganization`'s session resolver picks it, for a page without that middleware, as an account page's organization switcher.
- `Organization::find_by_host(host)` is the organization a host is for, by a verified custom domain or a subdomain, as `IdentifyOrganization`'s `domain` and `subdomain` resolvers find it, for code that runs before the route's middleware, as a `web` group middleware that reads the organization's settings.
- The README says how a lazy Inertia prop reads an organization's tables: Inertia resolves it once the route's middleware is done, off the organization's database and outside row-level security's transaction, though `Organization::current()` still names the organization, so it reads them in `organization.execute(..)`.

### Upgrading

Nothing to change. `InvitationMail` gains a public field, which breaks only a struct literal of it, and the package builds it. A view of your own at `resources/views/vendor/organization/mail/invitation.html` can name the inviter with `{{ inviter }}`.

## 0.5.2

Released on 2026-12-25, for `laravel-rust` 0.5.0.

No migrations.

- `InOrganization::run(|| work)` runs a job's `failed` hook's work in the organization and project the job was dispatched in, on its database, as the middleware runs `handle`. The queue runs the hook outside the job's middleware, so it ran in no organization. A trashed or suspended organization's job runs it too, as the job may have failed for that; a deleted one's fails with `TenantGone`.
- `Organization::dispatched_in()` is the key of the organization a queued job was dispatched in, from its payload, in its `failed` hook too, so a job needn't carry an `organization_id` of its own.

### Fixes

- `InOrganization` trusted an organization already current where a job ran, as `execute`'s is for a `sync` job or a test's `app.job(..)` inside its work, and ran the job as it was: on the central database, so a query of an organization's table failed with `NotInOrganizationDatabase`, and outside row-level security's transaction. Every job now runs on its organization's database, reloaded as a worker reloads it, and for the job alone, so `execute`'s organization stays as it was.
- Dropping an organization's database on PostgreSQL, at a purge or when a test drops the ones an earlier test left, ran `drop database .. with (force)`, which a role that isn't a superuser can't run without `pg_signal_backend` while an autovacuum worker is on the database: "permission denied to terminate process", now and then. The drop now ends the role's own connections to the database and runs a plain `drop database`, which waits a few seconds for the others, and tries again twice when one of the role's connections opened meanwhile.
- A purge on SQLite left the organization's database's `-wal` and `-shm` files while a connection to it was still open; it deletes them too.

### Upgrading

Nothing to change. A job that carries an `organization_id` for its `failed` hook can read `Organization::dispatched_in()` instead, or run the hook's work in `InOrganization::run`. A job middleware that entered `Organization::current()` again around `InOrganization` can go, and so can a `pg_signal_backend` grant made for the purge.

## 0.5.1

Released on 2026-12-25, for `laravel-rust` 0.5.0.

No migrations, and nothing changes for applications that don't use it.

- A members guard, for members kept in each organization's database, as stancl's tenant `users`, in place of the README's hand-written `RequestGuard`. `.members::<Member>()` on the provider registers the model; `MemberAuth<Member>`, a handler argument, signs members in with `attempt(email, &password)` or `login(&member)` and out with `logout()`, as `Auth<User>` does users; `AuthenticateMember` lets through the member signed in to the current organization, whom `Authenticated<Member>` gives. The session keeps the member's key under the organization's, and the sign-in binds it to the organization, as `ScopeSession` does, so the same session at another organization is the `403` `SessionOfAnotherOrganization`. The sign-in regenerates the session, `attempt` takes as long when no member matches, and a new password signs a member out of their other sessions.
- `AuthenticateMember` sends a browser guest to the organization's own `/login`, on its host, not the application's `#[auth::page(login)]`, and back with `Redirect::intended`; `AuthenticateMember::redirect_guests_to("/o/{organization}/login")` for routes the path names.
- In a shared database, members are a `#[belongs_to_organization]` model and sign in to their organization alone; a member model in one table for every organization stops the boot there.
- The README says how to seed organizations' rows: `laravel db:seed` runs in one transaction, so an organization it creates gets its database once that commits; seed its rows in `DatabasePerOrganization::seeder(..)` or a command.

### Upgrading

An application that copied the README's `Members` guard can keep it, or move to the helper: register the model with `.members::<Member>()`, put `AuthenticateMember` on the member routes in place of `ScopeSession` and `Authenticate::via::<Members>()`, and sign in with `MemberAuth<Member>`. The helper keeps members under its own session key, so members signed in through the old guard sign in again once.

## 0.5.0

Released on 2026-12-23, for `laravel-rust` 0.5.0.

For `laravel-rust` 0.5.0. 0.4.x stays the line for `laravel-rust` 0.4.0. No migrations, and the package's API is unchanged: it built on 0.5.0 as it was.

- Requires `laravel-rust` 0.5.0, with `laravel-rust-core` and `laravel-rust-database` at `=0.5.0` too.
- Code lookups count an address by `request.ip_network()`, the framework's IPv4 address or IPv6 /64, as its guest and login throttles do since 0.5. The package counted the same /64 itself before. The key's text changes, from `2001:db8::` to `2001:db8::/64`, so a count in progress starts again once, at the upgrade.
- The README says how to keep listeners of an event dispatched inside `execute` in its organization, below.

### Upgrading

Move the application to `laravel-rust` 0.5.0 with its upgrade guide, and set `laravel-organization = "0.5"`.

**Listeners of an event dispatched inside `execute` in a transaction** run outside its organization. That covers row-level security's transaction, a `db::transaction` in the work, and an outer transaction around `execute`. It was so on 0.4.x too, and laravel-rust 0.5.0 doesn't change it. The transaction holds the event until it commits, after `execute`'s work, and a queued listener's job is made then. An `InOrganization` listener runs in no organization. Inside an outer transaction, as a request's or an `InOrganization` job's with row-level security around `globex.execute(..)`, it runs in the outer organization: Acme's, for Globex's event. Listeners that aren't queued do the same. Run them at dispatch:
- Register a queued listener with `events.listen_at_dispatch(..)`. Its job is made as the event is dispatched, and pushed once the transaction commits.
- For a `#[listener(queued)]` in your `app` crate, which registers itself, mark the event `#[event(at_dispatch)]` instead.

**API clients on laravel-sanctum** take its release for laravel-rust 0.5, whose `HasApiTokens` names its token model: `impl HasApiTokens for User { type Token = laravel_sanctum::PersonalAccessToken; }`.

**Writes after a dropped connection:** laravel-rust 0.5 runs a write outside a transaction again when the connection drops, so a write the database committed can apply twice. Of the package's writes:
- An organization's, a membership's and an organization key's rows are unique, so a repeat fails rather than doubles.
- Updates, deletes and upserts repeat harmlessly.
- An audit entry may be recorded twice.
- A plan place's claim reads as taken, so the create fails with `PlanLimitReached` or takes another place. The claim then holds its place for a minute, as a failed create's does.
- With a database for each organization on PostgreSQL, `create database` fails with "already exists", so creating the organization fails though its row and database are there. `laravel organization:migrate --organization <slug>` then migrates it.

## 0.4.3

Released on 2026-12-21, for `laravel-rust` 0.4.0.

No migrations, and the plaintext export works as before.

- `export().encrypted()` writes the export, its JSON or, with `with_files()`, its zip, encrypted with the organization's key, as `storage().encrypted()` writes a file: AES-256-GCM in chunks of 64 KiB under a key of its own, with the organization and the path bound in, sealed a chunk at a time as the zip is made, so the export is never on the disk, or a bucket, in the clear. It decrypts only at its path, for its organization; among the organization's files, `storage().encrypted().get(..)` reads it too.
- `ExportFile::download()` is the response that downloads an export, `acme.zip` or `acme.json`, read from the disk a chunk at a time and, when it's encrypted, decrypted as it's sent: neither the zip nor its plaintext is whole in memory, a few 64 KiB chunks for each download, nor written anywhere, so a zip up to its 4 GiB downloads as a small one does. An encrypted export whose header or first chunk was changed fails the request; a chunk further on ends the response early, which the browser marks as a failed download. It refuses, with a `403`, while another organization is current. A plain export downloads as it's stored.
- `ExportFile` is `Serialize` and `Deserialize`, so an application keeps it, in a row or a job, until it's downloaded.
- `ExportFile::temporary_url` refuses an encrypted export, whose URL would download it encrypted, saying to answer with `download()`.
- `Invitation::is_lapsed()` is the condition for invitations that expired while open, never accepted, declined or revoked, as a code no one used, and `Invitation::lapsed_since(timestamp)` for those that lapsed after `timestamp`, as a daily job asks: `acme.invitations().filter(Invitation::is_lapsed() & Invitation::kind.eq(InvitationKind::Code))`.

### Fixes

- Privacy: every job queued in a request carried the user's IP address in its hidden context, for the audit log, so the `jobs` and `failed_jobs` tables kept users' addresses. The address stays in the request now, and the audit log records it for the actions taken there; an action a queued job takes is recorded with the user who dispatched it as the actor, as before, and no IP, where 0.4.2 recorded the request's.

### Upgrading

Jobs queued before the upgrade, and the rows already in `failed_jobs`, still hold the address until they run or are deleted: `laravel queue:forget {id}` deletes a failed job, and `laravel queue:flush` all of them.

## 0.4.2

Released on 2026-12-21, for `laravel-rust` 0.4.0.

No migrations; two behaviours change, see Upgrading.

- `require_row_level_security()`, and `ORGANIZATION_REQUIRE_RLS=true`, also refuse to start on PostgreSQL where a scoped model's table in the database has no row-level security policy, as `rls::enable` never ran for it, naming each table: "No row-level security policy protects `invoice_lines`, ..". `projects`, which the middleware reads before it sets the organization, is left out, as before. `row_level_security()` alone warns of them. MySQL and SQLite still check nothing.
- With `row_level_security()` on PostgreSQL, a request behind `IdentifyOrganization` that ends in an error rolls back what it wrote, as Laravel's `DB::transaction` does for an exception: a handler's or a later middleware's `Err`, as `abort(..)`, a failed validation or a `?`, which the framework renders as the response, where 0.4.1 committed it. A response the handler returns commits, whatever its status, so a handler that writes and then answers a `4xx` itself keeps its write. A request that looked up a code, with `find_by_code`, commits either way, so the lookup's count stands with a `database` cache store, whose writes are in the request's transaction. MySQL and SQLite run no request transaction, as before.

### Upgrading

With `require_row_level_security()` or `ORGANIZATION_REQUIRE_RLS=true`, give every scoped model's table a policy, `rls::enable(tx, "table")` in a new migration, before you deploy, or the server won't start: an application that protected only some tables started with 0.4.1. One that means to leave a table unprotected turns required mode off, and the warning names the table at each start.

With `row_level_security()` on PostgreSQL, a write that must stand when the request fails, as a count of failed sign-ins, answers with a response of its own, `Ok((StatusCode::UNPROCESSABLE_ENTITY, ..))`, rather than an `Err`, or keeps a rate limit's counts out of the request's transaction with a cache store other than `database` on the default connection, as Redis.

## 0.4.1

Released on 2026-12-21, for `laravel-rust` 0.4.0.

For 0.4.1, for `laravel-rust` 0.4.0: a server that refuses to start where row-level security can't hold, files encrypted with the organization's key, and the guard reading a table's name only where a table goes. No migrations, and nothing changes until an application asks for the first two.

- `OrganizationServiceProvider::require_row_level_security()` is `row_level_security()` on a server that refuses to start on PostgreSQL where it would warn: its database role is a superuser or has `BYPASSRLS`, as a hosting provider's owner role often is, or a table still has the policy from before 0.4, or the check can't run. So a `DATABASE_URL` left on the owner fails the deploy rather than leave the guard alone between organizations. `ORGANIZATION_REQUIRE_RLS`, the new `OrganizationConfig::require_row_level_security`, overrides it: `true` requires it of `row_level_security()` alone, as in production's environment, and `false` lets a command that runs as the owner start, as `ORGANIZATION_REQUIRE_RLS=false laravel migrate`. Warning stays the default; turn it on in production. Requiring it of a provider without `row_level_security()` stops the boot, saying to add it.
- `organization.storage().encrypted()`, and `storage()?.encrypted()` for the current organization, write and read files encrypted with the organization's key, as the bytes they are: `put(path, contents)`, `get(path)` and `delete(path)`, on any disk. Each file is AES-256-GCM in chunks of 64 KiB under a key of its own, the organization's expanded with a random salt (HKDF-SHA256), with its organization and path bound in, so a file grows by 39 bytes and 16 for each 64 KiB, where the `Encrypter`'s strings grew a PDF about 2.4 times; one changed by a byte, cut short, or copied to another path or organization fails to decrypt, saying so. It's the organization's key from `organization_keys`, which isn't rotated: after an `APP_KEY` rotation, with the old one in `APP_PREVIOUS_KEYS`, the files decrypt as before.
- `export().with_files()` puts the files `storage().encrypted()` wrote in the zip decrypted, so its owner can read them, and fails on one that doesn't decrypt; the rest go in as stored.

### Fixes

- The guard found a scoped table by its name anywhere in the SQL, so a column named after one, as `suggestions.people` with a scoped `people`, failed the query with `UnscopedQuery` for `Person`. It finds a table only where a table goes: after `from`, `join`, `update`, `into`, `using` or `table`, with its schema or not, and in a list of tables after a comma, as `from suggestions, people`, but not as a column, in a select's list, a `set` or an `order by`, nor as an alias, quoted or not. With a database for each organization, the guard of organizations' tables reads them the same way, and now finds a table in a list after a comma too.
- The guard checks what an `insert_using`, `insert into .. select ..`, reads, as any select, where it let an unscoped read of a scoped table through into another table; it reads PostgreSQL's `TABLE invoices` as a select; and it refuses a `MERGE` that names a scoped table outside `without_organization_scope`, as it does upserts.
- The guard read a comment as SQL, so a raw query's comment let an unscoped read of a scoped table through: one before the table's name, as `from /* all */ invoices`, hid the table, a statement that began with one, as `/* report */ select ..`, wasn't read at all, and a condition commented out, as `-- where organization_id = ?`, counted as the scope. It reads comments as each database does: `--` to the line's end, on MySQL only before a space, MySQL's `#`, and `/* */`, nested on PostgreSQL, but for MySQL's `/*! */` and MariaDB's `/*M! */`, whose contents run, and not inside quotes, `E'..'` and dollar quotes.
- The guard let these unscoped reads of a scoped table through too: `select*from invoices` and a quoted name touching a word, as `from"invoices"` or SQLite's `from[invoices]`; the second query of `(..)union(..)`, and of an `except` or `intersect`; a `VALUES` statement's subquery; `insert into archive table invoices`; and a table after PostgreSQL's `with ordinality` or MySQL's `use index for order by (..)` in a list of tables.
- `require_row_level_security()` let a server start where a table kept its policy but the policy didn't apply: row-level security turned off for the table, or not forced on a table the application's role owns, which the owner bypasses. It refuses those too, and `row_level_security()` warns of them.

### Upgrading

Set `laravel-organization = "0.4.1"` and update; there's nothing to migrate. With `row_level_security()` on PostgreSQL, connect as a role that's neither a superuser nor `BYPASSRLS`, then turn `require_row_level_security()` or `ORGANIZATION_REQUIRE_RLS=true` on in production, and run `migrate` as the owner with `ORGANIZATION_REQUIRE_RLS=false`. A query that read a scoped table unscoped through `insert_using`, `TABLE` or `VALUES`, past a comment, or in the second query of an `except` or `intersect`, or merged into one, now fails with `UnscopedQuery`, as its select would: scope it, or wrap it in `without_organization_scope`.

## 0.4.0

Released on 2026-12-21, for `laravel-rust` 0.4.0.

For 0.4.0, for `laravel-rust` 0.4.0: short invitation codes, strict row-level security, a key for each organization, exports with files, and bearer-token APIs in the README. Row-level security changed for applications that turned it on, on PostgreSQL, an export written to a file returns the file, and tests that reach organizations' files fake the disk: read Upgrading, below, before you update. Two migrations.

- `acme.invite_code().as_role(..).metadata(json).expires_in(..).create()` makes a short code, as `PARK-4821`, that whoever types it may accept once, with no address to match: four letters without `I` and `O`, a dash and four digits. `Invitation::find_by_code(&request, code)` and `find_by_code_or_fail` find it while it's open, in any case, with or without the dash or spaces; a code that's used up, revoked, declined or expired is the new `404` `CodeNotFound`, "No open code matches. Check it, or ask for a new one." It's shown once, as `plain_text_token`, and kept as its HMAC-SHA256 keyed with `APP_KEY`, since a plain hash of a code this short gives it away to whoever has the rows and tries every code; codes made before a rotation are found with `APP_PREVIOUS_KEYS`. `revoke()` withdraws it, and `find_by_token` never finds one, so the token lookup can't be used to guess codes.
- Every code lookup counts against the request's user's limit and its address's, an IPv6 address by its /64, 10 and 50 an hour, and past either one is the framework's `429` `TooManyAttempts`, on every server with a shared cache store. The provider's `.invitation_code_limits(per_user, per_ip)` changes them.
- Every kind of invitation takes `.metadata(json)`, kept in the new `invitations.metadata` column, and the new `invitations.kind` column, `InvitationKind::Email`, `Link` or `Code`, tells them apart.
- An email invitation and a code are used once in the database: `accept()` closes it in the join's transaction only while the database has it open, so two accepts on servers without a shared cache store, or one after a `revoke()` the join lock didn't see, no longer both join, and a link revoked meanwhile lets no one in. `decline()` and `revoke()` likewise close only an invitation the database has open, so a copy read before someone accepted it fails with `InvitationClosed("accepted")` where it marked the used invitation revoked.
- Row-level security is strict: `rls::enable`'s policy lets no row through and none in when no organization is set, where it let every row through, and a query of a protected table then fails with "No organization is set for row-level security, which protects `invoices`: run this inside `organization.execute(..)`, ..", from a function the policy calls, `laravel_organization_id(table)`, rather than come back empty. `rls::bypass(|| work)` runs code across organizations, as a scheduled command, a job without `InOrganization`, a seeder or a data migration, past the policies and the guard, in a transaction, or a savepoint of the one it's in, that sets `laravel_organization.bypass`; an `execute` inside it is held to its organization again. On MySQL and SQLite it's `without_organization_scope`.
- The purge and the export set the organization they're for, so with row-level security they reach its rows, and no one else's, with nothing set around them, as the daily `organization:purge` runs.
- A server that starts with `row_level_security()` on PostgreSQL logs a warning when its database role is a superuser or has `BYPASSRLS`, which no policy applies to, and when a table's policy is still the one from before, which lets every row through with no organization set.
- `organization.encrypter()` is the framework's `Encrypter` with a key of the organization's own, AES-256-GCM, made with the organization, so it commits or rolls back with its row (the first time it's asked for, for an organization from before), and the same on every server at once, kept in the new central `organization_keys` table encrypted with `APP_KEY`, and deleted with the organization, so a purge leaves what it encrypted unreadable. A backup taken before the purge still holds the key: the README says how long that lasts. Outside a transaction, a create whose key can't be stored, as before `laravel migrate` made the table, deletes the organization's row again, so a retry gets its slug. A purged organization's copy fails saying it was purged, and a key that doesn't decrypt with `APP_KEY` names `APP_PREVIOUS_KEYS`.
- `laravel_organization::encrypter()` is the current organization's, as `storage()` gives its files.
- `organization:keys` gives each organization without a key, as those from before 0.4, its key, outside a transaction.
- `acme.export().with_files()` writes a zip of `export.json` and the organization's files on the default disk, under `files/`, but for its earlier exports, among its files at `organizations/{id}/exports/{random}.zip`, which a purge deletes and no other export is written to, or `.store(path)` on `.disk(name)`, streaming each file into it a chunk at a time, and returns an `ExportFile`, whose `temporary_url(expiration)` is a signed download of it. `OrganizationExported` carries the zip's disk and path.
- `acme.export().store(path)` and `.disk(name)` return the `ExportFile` they wrote, its `disk` and `path`, with a `temporary_url` named `{slug}.json`, where they returned the JSON.
- `acme.export().decrypting(Note::body)` decrypts a column the application encrypted with the organization's key in the export, the zip's `export.json` too, so its owner reads it; without it, such a column is exported as stored.
- In a test (`APP_ENV=testing`, as `for_testing` sets), an organization's files on a disk the test didn't fake with `laravel::storage::fake(..)` are refused, with a message that says to fake it: a test's organizations are numbered from 1, as the development database's are, so a test's purge deleted, and its uploads and exports read and wrote, the development organization's files with the same key.
- The purge goes on without the `database` feature store's table, which a `laravel new` application that uses no flags lacks, where it failed with `no such table: features`.
- An export reads each scoped model's table once in a shared database, as its organization, where it read it on the central database first, outside the organization's transaction, which the strict policy refuses.
- The README's Current organization section shows an API behind laravel-sanctum's bearer tokens, `authenticate::<User>()`, or any `RequestGuard`, with the `X-Organization` header naming the organization, and a test pins it down: the guard's user must be a member, and a request with no header and no session is a `404`.

### Upgrading

For every application:

- **Run `laravel migrate` before the new version serves requests.** It adds `kind` and `metadata` to `invitations`, marking each existing invitation with an address `email` and the rest `link`, and creates `organization_keys`, without which creating an organization fails. Then run `laravel organization:keys` once, which gives each existing organization its key outside a transaction.
- **`is_link()` is true for links alone.** It was true for any invitation without an address, which a code is too. Code that told links from email invitations by `email.is_none()` reads `kind` instead.
- **`MemberInvited` is dispatched for codes too**, with no `email`, as for a link: a listener that emails `invitation.email` skips `None`.
- **`decline()` and `revoke()` on an out-of-date copy of an invitation someone has accepted fail** with `InvitationClosed("accepted")`, where 0.3 marked it revoked or declined; `accept()` of a link revoked in the meantime is refused too. Code that held an invitation across a request re-reads it first.
- **Keep `APP_KEY`.** Once an organization has a key, rotate `APP_KEY` with the old one in `APP_PREVIOUS_KEYS`, keep it there, and keep `APP_CIPHER`: they decrypt the organizations' keys, and without them what they encrypted is lost. A new organization gets its key as it's made; one from before gets it from `organization:keys`, or else the first time `encrypter()` asks, in the transaction that asks, if any, which a rollback takes the key back with.
- **`export().store(path)` and `export().disk(name)` await to the file they wrote**, an `ExportFile` with its `disk`, `path` and `temporary_url(..)`, where they awaited to the JSON. Code that used the JSON of a stored export awaits `export()` for it, or reads the file.
- **`export().disk(name)` without `store(path)` writes among the organization's files,** at `organizations/{id}/exports/{random}.json`, where it wrote `exports/{slug}.json`, so a purge deletes it and no rename or other organization ever writes over it. Code that read `exports/{slug}.json` takes the path from the `ExportFile`, or passes the old one to `.store(..)`. Exports written to `exports/` before stay there: delete those of purged organizations.
- **Tests that reach an organization's files fake the disk**, with `laravel::storage::fake("local")?` at the start, before anything reads it: a purge, an upload to `organization.storage()` and an export to a file fail in a test on a disk it didn't fake, where they read, zipped and deleted the development organizations' files with the same keys.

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
- **Wrap code across organizations in `rls::bypass`**, or its queries of a protected table fail, with "No organization is set for row-level security, which protects `invoices`: ..". It's code that runs outside a request behind `IdentifyOrganization`, a job with `InOrganization` and `execute`, and reaches a protected table:
  - `grep -rn "without_organization_scope" src database` finds most of it: each one in a command, a scheduled task, a job without `InOrganization`, a request outside `IdentifyOrganization`, a seeder or a migration becomes `rls::bypass(|| ..)`, which turns the guard off too. One inside a request behind `IdentifyOrganization` stays, as the request's organization is set.
  - A command, a scheduled task or a job without `InOrganization` that compares `organization_id` itself, as `Invoice::query().filter(Invoice::organization_id.eq(id))` or raw SQL through `db::query!`, which the guard lets through, runs inside `organization.execute(..)` for one organization, or `rls::bypass` for several.
  - A seeder that makes several organizations' rows, and a migration that changes a protected table's rows, run them inside `rls::bypass`. A migration's DDL needs nothing.
  - Then run the commands, the scheduler's tasks and the tests on PostgreSQL as the application's role, not a superuser: a query that fails with "No organization is set for row-level security" is one left. A query of a table with no rows can't tell, and comes back empty.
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
