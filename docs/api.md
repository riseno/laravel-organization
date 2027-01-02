# API reference

Every public item of `laravel_organization`, one line each. `use laravel_organization::prelude::*;`
imports the traits, the common types and `central`. Methods return `laravel::Result`; a failure carries an
[`Error`](#error) with its HTTP status.

## Setup

| Item | Signature | Does |
| --- | --- | --- |
| `OrganizationServiceProvider<U>` | `::<User>::new()` | Registers migrations, commands, the invitation view, events, the session the switcher uses, and the guard |
| | `.roles([Role, ..])` | The roles, highest first; must include `Role::Owner` |
| | `.permissions(role, [permission, ..])` | What members with `role` may do, as `invoices:update`; a `*` part is any one part, a last `*` the rest, and there are no exclusions. The owner has every permission, a role without a list none |
| | `.plans(impl PlanProvider)` | Seats and limits: a list, `[Plan, ..]`, or a provider of your own; `Unlimited` by default |
| | `.isolation(impl Isolation)` | How tenants are kept apart: `SharedDatabase` by default, or `DatabasePerOrganization` |
| | `.members::<Member>()` | Signs in members kept in each organization's database, a model that derives `Authenticatable`, with `MemberAuth` and `AuthenticateMember`; in a shared database it must be `#[belongs_to_organization]`, else the boot is refused |
| | `.dns(impl Dns)` | Where custom domains' TXT records are looked up; `SystemDns` by default |
| | `.verification_record(name, prefix)` | The TXT record that verifies a custom domain: `_laravel-organization` and `laravel-organization-verification=` by default; `ORGANIZATION_VERIFICATION_RECORD` and `ORGANIZATION_VERIFICATION_PREFIX` override it |
| | `.row_level_security()` | Run requests, jobs with `InOrganization` and `execute` in a transaction that sets the organization for PostgreSQL's row-level security, which a request that ends in an error (an `Err`, abort or panic, not a response it returns, whatever its status) rolls back, but for one that called `rls::commit_even_on_error()`, as a code lookup does; refused at boot with `DatabasePerOrganization`; a server warns when it starts as a superuser or `BYPASSRLS` role, with a table's policy from before 0.4, or with one that doesn't apply to its role, as row-level security is off for the table or not forced on its owner, and when a scoped table but `projects` has no policy |
| | `.require_row_level_security()` | `row_level_security()`, on a server that refuses to start on PostgreSQL where it would warn, naming each scoped table without a policy; `ORGANIZATION_REQUIRE_RLS` overrides it, `true` for `row_level_security()` alone and `false` for a command run as the owner, as `migrate`; nothing on MySQL and SQLite |
| | `.invitation_code_limits(per_user, per_ip)` | How many code lookups a user, and an address, an IPv6 one by its /64, may make: `Limit::per_hour(10)` and `Limit::per_hour(50)` by default |
| `HasOrganizations` | `impl HasOrganizations for User {}` | The user as a member; its key is a `UserKey`: the `u64` that `laravel new` generates, or an `i64` |
| `UserKey` | `u64`, `i64`; `.to_i64()`, `from_i64(key)` | A user model's key, which the package keeps as an `i64` |
| `OrganizationConfig` | section | `resolvers`, `header`, `project_header`, `domain`, `projects`, `personal`, `invitation_lifetime`, `invitation_url`, `purge_after_days`, `verification_record`, `verification_prefix` (`Option<String>`, `None` leaves them to the provider), `require_row_level_security` (`Option<bool>`, `None` leaves it to the provider), `roles` |
| `Resolver` | `Domain`, `Subdomain`, `Path`, `Header`, `Session` | `Resolver::ALL` is the default order; `.name()`; parses from its name |

## Tenants

| Item | Signature | Does |
| --- | --- | --- |
| `Organization` | `#[model]`: `id, owner_id, name, slug, personal, settings, deleted_at, suspended_at, created_at, updated_at` | Created with `create!(Organization { name, owner_id })`; slug from the name, transliterated to ASCII, unique, lowercase letters, digits and dashes; route key `slug` |
| | `.projects()`, `.invitations()` | Relation queries |
| | `Organization::current() -> Option<Organization>` | The current organization |
| | `Organization::find_by_host(host).await -> Option<Organization>` | The organization a host is for, as the configured `domain` and `subdomain` resolvers find it, not trashed; for code before the route's middleware, as a `web` group middleware; it makes nothing current |
| | `Organization::dispatched_in() -> Option<i64>` | The key of the organization the queued job was dispatched in, from its payload, in its `failed` hook too; elsewhere the current one's |
| | `.make_current()`, `Organization::forget_current()` | Set or clear it, not the database: with `DatabasePerOrganization`, `execute` switches that |
| | `.execute(\|\| work).await -> Result<T>` | Run `work`, which returns a `laravel::Result<T>`, as this organization, for `work` alone: `execute`s at once each see their own; a task `work` spawns doesn't |
| | `.trash()`, `.restore()`, `.trashed() -> bool` | Soft deletes, purged after `ORGANIZATION_PURGE_AFTER_DAYS`; `delete()` removes for good |
| | `.suspend()`, `.unsuspend()`, `.suspended() -> bool` | `IdentifyOrganization` refuses a suspended organization with a `403` page |
| | `.purge()` | Delete it with its memberships, invitations, projects, every scoped model's rows, its files on the default disk, with the `database` feature store its and its projects' flag values when the store's table is there, and with `DatabasePerOrganization` its database |
| | `.export() -> Export` | Await for every row as JSON, keyed by table: its own, its members', invitations', domains' and audit log's, each scoped model's, and in a database of its own every row of each `#[in_organization_database]` model's table |
| `Export` | `.store(path) -> Export<ExportFile>`, `.disk(name) -> Export<ExportFile>` | Write it to a file instead, and await for the `ExportFile`: the default disk, or among the organization's files on `name`, at `organizations/{id}/exports/{random}.json` |
| | `.with_files() -> Export<ExportFile>` | A zip instead, of `export.json` and the organization's files on the default disk under `files/`, those `storage().encrypted()` wrote decrypted (one that doesn't decrypt fails the export), its entries stored, but for the organization's earlier exports, streamed to `organizations/{id}/exports/{random}.zip` on the default disk, among its files, which a purge deletes, or the path and disk given; past 4 GiB or 65,535 files it fails, as it has no ZIP64 |
| | `.encrypted() -> Export<ExportFile>` | Write the JSON or the zip encrypted with the organization's key, as `storage().encrypted()` does a file, a chunk at a time, so its plaintext is never on the disk; it decrypts only at its path, for its organization |
| | `.decrypting(M::column)` | Decrypt the column, which the application encrypted with `encrypter()`, in the JSON and the zip's; a value the key didn't encrypt fails the export |
| `ExportFile` | `disk, path`; `Serialize`, `Deserialize` | The JSON or zip written; keep it to download it later, but never take one from a request |
| | `.temporary_url(expiration) -> String` | A signed download of it, named `{slug}.json` or `{slug}.zip`, until `expiration`; refused for an encrypted export, which it would download encrypted |
| | `.download().await -> Result<Download>` | The response that downloads it, named as `temporary_url`'s, read from the disk and sent a chunk at a time, decrypted as it's sent when encrypted, so neither it nor its plaintext is whole in memory (a few 64 KiB chunks a download), up to the zip's 4 GiB. `403` while another organization is current; an encrypted file that doesn't decrypt fails before the response starts when its header or first chunk is wrong, and ends the response early, a failed download, at a later chunk |
| | `.encrypter() -> Encrypter` | The framework's `Encrypter` with the organization's own AES-256-GCM key, made with the organization, which isn't created without it (on first use, or by `organization:keys`, for one from before 0.4), the same on every server, kept in `organization_keys` encrypted with `APP_KEY` (and `APP_PREVIOUS_KEYS`), and deleted with the organization; a backup taken before keeps it. Fails saying so for a purged organization, and naming `APP_PREVIOUS_KEYS` for a key it can't decrypt |
| | `.transfer_ownership(&user)` | Make a member the owner; the old owner becomes the highest role below owner |
| | `.invite(email) -> PendingInvitation` | Start an email invitation |
| | `.invite_link() -> PendingInviteLink` | Start an invitation link |
| | `.invite_code() -> PendingInviteCode` | Start a short code, as `PARK-4821` |
| `Project` | `#[model]`, `#[belongs_to_organization]`: `id, organization_id, owner_id, name, slug, settings, plan_slot, deleted_at, created_at, updated_at` | Created with `create!(org.projects() { name })`; slug unique in the organization, lowercase letters, digits and dashes; owner defaults to the organization's; `plan_slot` is its place in the plan's `projects`, claimed in `project_plan_slots` before the write and unique in the organization (`None` while trashed or without a limit) |
| | `Project::scoped() -> Builder<Project>` | The current organization's projects that aren't trashed, as soft deletes |
| | `Project::with_trashed()`, `Project::only_trashed()` | Trashed ones too, or those alone, as Laravel's `withTrashed()` and `onlyTrashed()`: `Project::only_trashed().find_or_fail(id)` for a restore route |
| | `Project::current() -> Option<Project>` | The current project |
| | `.execute(\|\| work).await -> Result<T>` | Run `work` with this project and its organization current, as `Organization::execute` does |
| | `.trash()`, `.restore()`, `.trashed()` | Soft deletes: trashing frees the project's place in the plan, and restoring claims one, else `PlanLimitReached`; a `{project}` route doesn't resolve a trashed project |
| | `.organization()` | Relation query |
| `HasSettings` | `.settings() -> Settings`, `.settings_mut() -> SettingsMut` | On `Organization` and `Project`: to read from `&self`, and to change from `&mut self` |
| `Settings` | `.get::<T>(key) -> Option<T>`, `.get_or(key, default) -> T`, `.has(key) -> bool` | Read the `settings` column by dot path, as `billing.currency` |
| `SettingsMut` | `.set(key, value)`, `.forget(key)` | Change it as the database has it, with the row locked, save it, and refresh the model |
| `HasFeatures` (the framework's) | `.features().active(flag)`, `.activate(flag)`, .. | Implemented for `Organization` (`Organization\|{id}`) and `Project` (`Project\|{id}`); the `database` store needs the framework's `features` table, a migration of `laravel::feature::table!();` |
| `Tenant` | trait: `LEVEL`, `organization_id()`, `owner_id()`, `parents()` | A level with members; implemented by `Organization`, `Project`, and an app's own level, such as an `Environment` marked `#[belongs_to_project]` and bound with `Scoped<Environment>` |
| | `.members() -> Members` | Everyone with a role here, owner first; await it for `Vec<Member>` |
| `Members` | `.with_users::<User>() -> Vec<MemberWithUser<User>>` | Each member with their user, in the same order |
| | `.add_member(&user, role) -> Member` | Organization: join (checks seats). Below: set an override |
| | `.update_role(&user, role) -> Member` | Change the role here |
| | `.remove_member(&user)` | Organization: leave, with every override. Below: clear the override |
| `Member` | `user_id, role, inherited, joined_at` | A member's role somewhere |
| `MemberWithUser<U>` | `user, member`; derefs to `Member` | A member with their user, as `member.user.name` and `member.role` |

## Users and roles

| Item | Signature | Does |
| --- | --- | --- |
| `HasOrganizations` | `.user_id() -> i64` | The key as the package keeps it, for `owner_id` and comparing with `Member::user_id` |
| | `.organizations() -> Vec<Organization>` | Owned or joined, not trashed, oldest first |
| | `.role_in(&tenant) -> Option<Role>` | Override here, else the nearest above, else the organization role |
| | `.has_role_in(&tenant, role) -> bool` | That role or a higher one |
| | `.has_permission_in(&tenant, permission) -> bool` | Their role there has the permission, as `invoices:*` covers `invoices:update`; the owner has every one |
| | `.permissions_in(&tenant) -> Vec<String>` | Their role's permissions there: `["*"]` for the owner, none for someone who isn't a member |
| | `.is_member_of(&tenant) -> bool` | Any role there |
| | `.owns(&organization) -> bool` | Is the owner |
| | `.switch_to(&organization)` | Make it current and keep it in the session |
| | `.current_organization() -> Option<Organization>` | The session's organization, as `IdentifyOrganization`'s session resolver picks it: the one switched to, else the personal one, else the first joined; for pages without the middleware |
| | `.invitation_email() -> Option<String>` | The `email` column; override for another source |
| `Role` | `Owner`, `Admin`, `Member`, `Custom(&'static str)` | Compares and stores by name; a form field that takes a configured role but `owner`, and fails another with "The selected role is invalid.", which the field's `invalid = ".."` replaces |
| | `Role::custom(name)`, `.name()`, `Role::DEFAULT` | A role of your own, its name, the default list |

## Invitations

| Item | Signature | Does |
| --- | --- | --- |
| `PendingInvitation` | `.as_role(role)`, `.expires_in(span)`, `.invited_by(&user)`, `.metadata(json)` | Options; `Role::Member` and `ORGANIZATION_INVITATION_LIFETIME` by default |
| | `.send() -> NewInvitation` | Store and email it; refuses members, pending duplicates and a full plan |
| `PendingInviteLink` | `.as_role(role)`, `.expires_in(span)`, `.invited_by(&user)`, `.metadata(json)` | Options |
| | `.create() -> NewInvitation` | Store the link |
| `PendingInviteCode` | `.as_role(role)`, `.expires_in(span)`, `.invited_by(&user)`, `.metadata(json)` | Options |
| | `.create() -> NewInvitation` | Store a new code: four letters, no `I` or `O`, a dash and four digits |
| `NewInvitation` | `invitation, plain_text_token`; derefs to `Invitation` | The invitation just made, with its token or code, which only it has |
| | `.url() -> String` | The accept page, from `ORGANIZATION_INVITATION_URL`, for an email invitation or a link |
| `Invitation` | `#[model]`: `id, organization_id, kind, email, role, metadata, invited_by, uses, expires_at, accepted_at, declined_at, revoked_at, created_at, updated_at` | `email` is `None` for a link or a code; the table keeps the token's SHA-256, or the code's HMAC-SHA256 keyed with `APP_KEY` |
| | `Invitation::find_by_token(token) -> Option<Invitation>` | Hash the token and look it up; never a code |
| | `Invitation::find_by_token_or_fail(token) -> Invitation` | Or a `404`; the link's `GET` page, open to guests, shows it from here |
| | `Invitation::find_by_code(&request, code) -> Option<Invitation>` | Look up an open code in any case, with or without its dash, under `APP_KEY` or `APP_PREVIOUS_KEYS`; `None` for one used up, revoked, declined or expired; counts against the request's user's and address's limits, `TooManyAttempts` (`429`) past either |
| | `Invitation::find_by_code_or_fail(&request, code) -> Invitation` | Or `CodeNotFound`, a `404` |
| `InvitationKind` | `Email`, `Link`, `Code` | An invitation's `kind`, stored as `email`, `link` and `code` |
| | `Invitation::is_pending() -> Condition` | Open and unexpired, for `.filter(..)` |
| | `Invitation::is_lapsed() -> Condition`, `Invitation::lapsed_since(timestamp) -> Condition` | Expired while open, never accepted, declined or revoked, as an unused code; and of those, the ones whose expiry came after `timestamp` |
| | `.accept(&user) -> Member` | Join with its role; checks expiry, recipient, suspension, membership, seats; closes an email invitation or a code in the join's transaction, only while the database has it open, so it's used once on any servers. The page's `POST`, behind `Authenticate`: a guest signs up or logs in first |
| | `.decline()`, `.revoke()` | Close it, only while the database has it open; a link can't be declined |
| | `.is_link() -> bool` | A link, which many may accept |
| `InvitationMail` | `#[derive(Mailable)]`: `organization, inviter, email, role, url, expires_on` | The email; view `organization::mail.invitation`. `inviter` is the `name` of the user `invited_by` named, if any. `expires_on` is in UTC, as `2026-12-16 14:30 UTC` |
| `Organization` | `.auto_join(domain) -> AutoJoin` | Let verified addresses at a verified domain join; await to save |
| | `.stop_auto_join(domain)` | Stop it |
| `AutoJoin` | `.as_role(role)`, `.at_signup()` | `Role::Member` by default; join by themselves once verified |
| `HasOrganizations` | `.joinable_organizations() -> Vec<Organization>`, `.join(&organization) -> Member` | Join by the address's domain; checks the seats |
| | `.email_verified() -> bool` | The `email_verified_at` column; override for another source |

## Plans

| Item | Signature | Does |
| --- | --- | --- |
| `Plan` | `Plan::new(name)`, `Plan::unlimited()`, `pub name` | A plan with no limits yet |
| | `.seats(n)`, `.max(limit, n)` | At most `n` members (counting the owner), or `n` of `limit` |
| | `.limit(limit) -> Option<u64>` | How many the plan allows; `None` for no limit |
| | `.allows(limit, count) -> bool`, `.authorize(limit, count)` | Check a count, or fail with `PlanLimitReached` |
| `Organization` | `.plan() -> Plan` | The organization's plan, from the provider |
| `PlanProvider` | `async fn plan(&self, &Organization) -> Result<Plan>` | Where plans come from; `[Plan; N]` and `Vec<Plan>` pick by the `plan` setting, else the first |
| `Unlimited` | `PlanProvider` | `Plan::unlimited()` for every organization |

## Custom domains

| Item | Signature | Does |
| --- | --- | --- |
| `Organization` | `.domains() -> Domains` | Its custom domains |
| `Domains` | `.add(domain) -> Domain` | Add one, unverified; adding one it has returns it |
| | `.find(domain) -> Option<Domain>`, `.all() -> Vec<Domain>` | Look them up |
| | `.verify(domain) -> bool`, `.remove(domain)` | Verify or remove one by name |
| `Domain` | `#[model]`, central: `id, organization_id, domain, token, verified_at, checked_at, auto_join_role, auto_join_at_signup, created_at, updated_at` | The `organization_domains` table |
| | `.txt_record() -> TxtRecord`, `.verified() -> bool`, `.verify() -> bool` | The record to publish; look it up, or the default record, and keep the result |
| `TxtRecord` | `name, value`; `Display` | `{name}.{domain}` TXT `{prefix}{token}`, as `.verification_record` or the environment names them |
| `Dns` | `async fn txt(&self, name) -> Result<Vec<String>>` | TXT lookups |
| `SystemDns` | `Dns` | The system's resolver, through hickory-resolver |
| `FakeDns` | `Dns`; `.publish(record)`, `.unpublish(name)` | For tests: answers with what was published |
| `dns::fake()` | `-> FakeDns` | Make the application's lookups go to a new `FakeDns`, and return it, as `mail::fake()` does |

## The current tenant

| Item | Signature | Does |
| --- | --- | --- |
| `IdentifyOrganization` | middleware | Resolves the organization (and the project from `{project}` or `X-Project`), checks membership, makes them current, shares them with views and Inertia (`id`, `name`, `slug`, and the organization's `personal`). A route's `{organization}` must name the one resolved, and every resolver but the session that names one must name it too, whatever the order; a host that isn't a verified domain names nothing. An impersonation reaches only its own, and Inertia pages get it as `impersonation` (`impersonator_id`, `user_id`, `organization`) |
| | `IdentifyOrganization::guests()` | For routes before sign-in: resolves the organization by domain, subdomain, path or header, not the session, with no user or membership, and makes it current, on its database, as for members; a project only by the route's `{project}`, not `X-Project`. `NoOrganizationNamed` or `OrganizationNotFound` (`404`) for no name, an unknown or a trashed one, `Suspended` (`403`) |
| `ScopeSession` | route middleware | After either `IdentifyOrganization`: the first request through it binds the session to the current organization, and a session bound to another is refused with `SessionOfAnotherOrganization`. `MemberAuth` and `AuthenticateMember` do it for members already |
| `MemberAuth<M>` | extractor | Signs the `.members::<M>()` model in and out of the current organization, as `Auth<User>` does users; a server error for another model or none |
| `MemberGuard<M>` | request guard | The guard the provider registers for `.members::<M>()`, for `Authenticate::via` or an admin panel: the member `MemberAuth` signed in to the current organization, nobody when none is current. It doesn't refuse a session bound to another organization, as `AuthenticateMember` does |
| | `.attempt(login, &password).await -> M` | Finds the member by their login field, as `email`, in the current organization, checks the password, as long when none matches, and signs them in; "These credentials do not match our records." on the field otherwise. Throttled as `Auth`'s: five a minute for the login from one client network, in this organization, then `429` and `LoginThrottled` |
| | `.attempt(..).throttle(limit)`, `.without_throttling()` | Another limit than five a minute, or none; `PendingMemberAttempt`, a future. Keep a route `Throttle` too, for the limit on one address across all logins |
| | `.login(&member)` | Signs in a member read in this organization, as after SSO: a new session id, the member's key under the organization's, and the session bound to it; `SessionOfAnotherOrganization` for one bound to another |
| | `.logout()` | Ends the session, its binding with it |
| `AuthenticateMember` | route middleware | After `IdentifyOrganization::guests()`: lets through the member `MemberAuth` signed in to the current organization, whom `Authenticated<M>` gives; a password changed since signs them out. A session bound to another organization is `SessionOfAnotherOrganization`, a browser guest goes to the organization's `/login`, on its host, remembered for `Redirect::intended`, and a JSON client gets a `401` |
| | `AuthenticateMember::redirect_guests_to(path)` | Sends guests to `path` instead, `{organization}` in it the slug, as `/o/{organization}/login` |
| `RequireRole(role)` | route middleware | After `IdentifyOrganization`: lets through members whose role in the current project, else the organization, is `role` or higher; `MissingRole` otherwise |
| `RequirePermission(permission)` | route middleware | After `IdentifyOrganization`: lets through members whose role in the current project, else the organization, has the permission; `MissingPermission` otherwise |
| `Current<T>` | extractor for `Organization` and `Project` | The current one, or `NoCurrentOrganization` / `NoCurrentProject` |
| `without_organization_scope(future).await` | fn | Run `future` with the tenant checks off |
| `InOrganization` | job middleware | Return it from a job's `middleware`: each attempt reloads the organization and project it was dispatched in, or else the one `execute` made current, and makes them current on its database, and fails the job for good with `TenantGone` or `Suspended`. A job without it runs in none |
| | `.delete_when_missing()` | Delete the job instead when its organization or project is trashed or deleted, as `$deleteWhenMissingModels` |
| | `.release_when_suspended(delay)` | Put the job back on the queue for `delay` instead while its organization is suspended; counts toward its tries, so give the job `retry_for` or `tries`: with one try it fails on the run after the release |
| | `InOrganization::run(\|\| work).await -> Result<T>` | Run `work` in the organization and project the job was dispatched in, on its database, as the middleware runs `handle`: for the job's `failed` hook, which runs outside its middleware; a trashed or suspended organization's too, `TenantGone` for a deleted one |

## Scoped models

| Item | Signature | Does |
| --- | --- | --- |
| `#[belongs_to_organization]` | attribute above `#[model]`, needs `organization_id: i64` | Implements `BelongsToTenant`, adds the hooks, registers the table with the guard |
| `#[belongs_to_project]` | attribute above `#[model]`, needs `project_id: i64` | The same for the current project, plus `BelongsToProject` |
| `#[in_organization_database]` | attribute above `#[model]` | With `DatabasePerOrganization`, keeps the model's table to each organization's database: a query of it on the central database, or on another organization's, fails; scoped models' tables count too. Nothing with `SharedDatabase` |
| `BelongsToTenant` | `M::scoped() -> Builder<M>` | The current tenant's rows; `Project`'s leave the trashed out |
| | `M::tenant_scope() -> Condition` | The condition, for relations and eager loads |
| | `M::without_organization_scope() -> Builder<M>` | Every tenant's rows |
| `BelongsToProject` | `M::without_project_scope() -> Builder<M>` | Every project's rows in the current organization |
| `Scoped<M>` | extractor | Route model binding within the current tenant; another tenant's key is a `404` |
| `hooks::creating`, `async hooks::updating`, `async hooks::deleting` | fns | The tenant checks, for a model with `#[model(hooks)]` of its own; `updating` and `deleting` read the row by its key within the tenant |
| `OrganizationRules` | `Rule::unique_in_organization(M::column) -> Unique` | The framework's `unique`, within the current tenant; `ignore`, `filter` and `message` work on it |
| | `Rule::exists_in_organization(M::column) -> Exists` | The framework's `exists`, within the current tenant |
| | `#[validate(unique(M::column, filter = M::tenant_scope()))]` | The same, in an attribute; `exists` too |
| `OrganizationSlug` | `ValidationRule`: `#[validate(OrganizationSlug)]`, `Rule::custom(OrganizationSlug)` | The rule organizations' and projects' slugs follow: lowercase letters, digits and dashes. A slug taken after `unique` passed is refused as `unique` refuses it, not with a `500` |
| `Isolation` | `connection(&Organization) -> Option<String>`, `scopes_rows() -> bool`, `check()` | How tenants are kept apart |
| | `async create_database(&Organization)`, `async migrate(&Organization) -> usize`, `async seed(&Organization)`, `async drop_database(&Organization)` | An organization's own database, if it has one; nothing by default |
| `SharedDatabase` | `Isolation` | One database, rows scoped by their tenant column; the default |
| `DatabasePerOrganization` | `Isolation`: `::new()`, `.migrations(Migrations)`, `.database(\|organization\| name)` | A database for each organization, `{database}_organization{id}`, on the default connection's server, or under `refresh_database` `{copy}_organization{id}` after the test's copy, which the next test on the copy drops; the framework's database stores that name no connection are pointed at the central one, their keys every organization's; queue workers register every organization's connection when they start and every minute, with the `laravel-organization:connections` tick, not a command (a test runs it with `app.tick(..)`); an organization's table named as the user model's, one of the package's or a framework store's that the application uses stops the boot |
| | `.pool(\|pool\| pool.max_connections(n))` | Each organization's pool, from 1 connection closed after 60 seconds unused; a server warns when it starts if its central pool and every organization's could pass the database's `max_connections` |
| | `.seeder(tenant)` | A `#[seeder]` fn, run as the organization in a transaction on its database: after a new organization's migrations, and with `organization:migrate --seed` |
| `central(\|\| work)` | `async fn -> output` | Run `work` on the central database, from inside an organization with its own |
| `rls::enable(tx, table)`, `rls::disable(tx, table)` | migration helpers | Row-level security on a scoped model's table, by `laravel_organization.organization_id`; a query of it when that's unset, outside `rls::bypass`, fails with an error that says where to run it. Nothing on MySQL and SQLite |
| `rls::commit_even_on_error()` | fn | Commit the request's transaction even if the request then ends in an error, for a write that must stand, as a claimed sign-in or a lockout count; all its writes stay, in its organization, on its connection; nothing outside a request behind `IdentifyOrganization` with row-level security |
| `rls::bypass(\|\| work).await -> Result<T>` | fn | Run `work` past the policies and the guard, for code across organizations: a command, a job without `InOrganization`, a request outside `IdentifyOrganization`, a seeder, a data migration; an `execute` inside it is held to its organization again; `without_organization_scope` on MySQL and SQLite |

## Beyond the database

| Item | Signature | Does |
| --- | --- | --- |
| `cache()` | `-> Result<OrganizationCache>` | The current organization's cache; `NoCurrentOrganization` without one |
| `Organization` | `.cache() -> OrganizationCache` | Its cache: keys under `organization:{id}:` in the default store |
| `OrganizationCache` | `.store(name)`, `.key(key) -> String` | Another store; the key it gives the store, which adds the cache's prefix |
| | `.get`, `.has`, `.put`, `.add`, `.remember`, `.pull`, `.forget`, `.increment`, `.lock` | The framework's `Repository` methods, with the organization in the key |
| `storage()` | `-> Result<OrganizationStorage>` | The current organization's files |
| `encrypter().await` | `-> Result<Encrypter>` | The current organization's `encrypter()`; `NoCurrentOrganization` without one |
| `Organization` | `.storage() -> OrganizationStorage` | Its files: paths under `organizations/{id}/` on the default disk; in a test (`APP_ENV=testing`), a disk the test didn't fake with `storage::fake` is refused, as its organizations share keys with the development ones |
| `OrganizationStorage` | `.disk(name)`, `.path(path) -> String` | Another disk; the path as stored |
| | `.put`, `.get`, `.exists`, `.delete`, `.url`, `.files`, `.all_files`, `.delete_directory` | The framework's `Disk` methods, paths relative to the organization |
| | `.encrypted() -> EncryptedStorage` | The same directory, its files encrypted with the organization's key |
| `EncryptedStorage` | `.put(path, contents)`, `.get(path) -> Bytes`, `.delete(path)` | AES-256-GCM over the file's bytes in 64 KiB chunks, under a key of the file's own from the organization's and a random salt, its path and organization bound in: 39 bytes more and 16 for each 64 KiB. A file changed, cut short, or copied to another path or organization fails to decrypt, as does one `put` didn't write; `put` and `get` hold the file in memory |
| `Organization` | `.channel(name) -> Result<Channel>` | The private channel `organizations.{slug}.{name}` |
| | `.broadcast(name) -> PendingChannel` | A one-off broadcast on it |
| `OrganizationChannels` | `channel.organizations()` | On `Channels`: members may subscribe to `organizations.{slug}` and `organizations.{slug}.{name}` |
| Log context | `organization_id`, `project_id` | Added while an organization or project is current; an `organization` span wraps requests and `execute` |

## Impersonation and the audit log

| Item | Signature | Does |
| --- | --- | --- |
| `Impersonate` | `auth.impersonate(&organization, &member)` | On `Auth<U>`: sign in as the member, if `OrganizationPolicy::impersonate` allows |
| | `auth.leave_impersonation()` | Sign the admin back in |
| `leave_impersonation::<U>` | handler | Leaves and redirects to `/`; route it at `POST /impersonation/leave` |
| `impersonation()` | `-> Option<Impersonation>` | The session's impersonation |
| `ProtectFromImpersonation` | middleware | A `403` while impersonating, for the member's account routes, as their password |
| `Impersonation` | `impersonator_id, user_id, user, organization_id, organization` | Views get it as `impersonation`; Inertia pages behind `IdentifyOrganization` get `impersonator_id`, `user_id` and `organization` |
| `organization::impersonation` | view | The banner, with a form that leaves |
| `Audit` | `#[model]`, central: `id, organization_id, action, actor_id, target_id, details, ip, created_at` | The `organization_audit` table; `organization.audit()` queries it; `ip` is the request's, `None` for an action a queued job took |

## Policies

| Item | Abilities |
| --- | --- |
| `OrganizationPolicy` | `view` (members), `update`, `invite`, `manage_members`, `create_project` (admins), `impersonate` with `(&organization, &member)` (admins, of members below them), `delete`, `transfer_ownership` (owner) |
| `ProjectPolicy` | `view` (members), `update`, `delete`, `manage_members` (admins, by the role in the project) |

Use them as `user.can(OrganizationPolicy::invite, &org)` or `user.authorize(..)`. They check roles; a policy of the application's checks permissions with `user.has_permission_in(project, "tasks:create").await`.

## Events

| Event | Fields | When |
| --- | --- | --- |
| `OrganizationCreated` | `organization` | After every create of the model |
| `ProjectCreated` | `project` | After every create of the model |
| `OrganizationTrashed`, `OrganizationRestored` | `organization` | `trash()` and `restore()`; deleting a user, with `user.delete()` or `User::destroy(..)` but not a query delete, trashes the organizations they own |
| `ProjectTrashed`, `ProjectRestored` | `project` | `trash()` and `restore()` |
| `MemberInvited` | `organization, invitation` | An email invitation is sent, or a link or a code created |
| `InvitationDeclined`, `InvitationRevoked` | `invitation` | `decline()` and `revoke()` |
| `MemberJoined` | `organization, user_id, role, invitation: Option<Invitation>` | `accept()`, `join()` or `add_member()` in an organization, with the invitation if any |
| `MemberRemoved` | `organization, user_id` | `remove_member()` in an organization |
| `RoleChanged` | `organization, level, tenant_id, user_id, from, to` | A role changes in an organization, or a project's override is set or cleared |
| `OwnershipTransferred` | `organization, from, to` | `transfer_ownership()` |
| `OrganizationSwitched` | `organization, user_id` | `switch_to()` |
| `OrganizationSuspended`, `OrganizationUnsuspended` | `organization` | `suspend()` and `unsuspend()` |
| `OrganizationPurged` | `organization` | `purge()`, by hand or by `organization:purge` |
| `OrganizationExported` | `organization, disk, path` | `export()`, `store(..)`, `disk(..)`, `with_files()` and `encrypted()`, with the `disk` and `path` it was written to |
| `ImpersonationStarted`, `ImpersonationStopped` | `organization, impersonator_id, user_id` | `auth.impersonate()` and `auth.leave_impersonation()` |
| `DomainVerified`, `DomainUnverified` | `organization, domain` | A custom domain's TXT record is found, or is gone |

## Commands

| Command | Does |
| --- | --- |
| `organization:create <name> --owner <email> [--slug <slug>] [--personal]` | Create an organization |
| `organization:list [--trashed]` | List organizations with owner, member count (the central memberships) and status |
| `organization:keys` | Give each organization without a key, as one from before 0.4, its key, outside a transaction; run it once after `laravel migrate` |
| `organization:purge` | Purge organizations trashed longer ago than `ORGANIZATION_PURGE_AFTER_DAYS`; scheduled daily |
| `organization:verify-domains` | Check every custom domain's TXT record again; scheduled daily |
| `organization:migrate [--organization <slug>] [--seed] [--parallel <n>]` | Create and migrate each organization's own database, with `DatabasePerOrganization`, and with `--seed` seed it; `n` at a time, one server at a time for each organization's database. Goes on past a failure, then exits non-zero naming each organization that failed |

## Error

A refusal's message, which a `4xx` response shows, is for the end user and says what they can do in
plain words. What the developer can do instead, as raising a plan's limit, is in the error's
`Debug`, in the log at `debug` when it's rendered, and in each variant's rustdoc.

| Variant | Status | When |
| --- | --- | --- |
| `NoCurrentOrganization`, `NoCurrentProject` | 500 | Scoped code ran with no tenant current, or, with `DatabasePerOrganization`, a query of an organization's table on the central database outside any organization |
| `JobNotInOrganization` | 500 | A job dispatched inside an organization ran scoped code without `InOrganization` |
| `TenantGone { level, id }` | 500 | A job's organization or project was trashed or deleted after it was dispatched |
| `UnscopedQuery { model, table, column, level }` | 500 | A query of a scoped table without its tenant column, or an upsert, `insert_or_ignore` or `REPLACE` of one |
| `UnscopedInsert { model, table, column, level }` | 500 | An insert of a scoped table that ran no hooks, such as `Invoice::insert`, inside a tenant |
| `CrossTenantWrite { model, level }` | 403 | A write to another tenant's row, or moving a row |
| `NotInOrganizationDatabase { table }` | 500 | With `DatabasePerOrganization`, a query of an organization's table inside an organization on another database: the central one, inside `central` or after `make_current`, which doesn't switch databases, or another organization's |
| `OrganizationNotFound(name)`, `ProjectNotFound(name)` | 404 | The request names nothing that exists, or its route names another organization than its domain, subdomain or header; or a project's create in a trashed organization |
| `NoOrganizationNamed` | 404 | No resolver found a name; with a session, the user belongs to no organization |
| `Unauthenticated` | 401 | A guest on an organization's route |
| `NotAMember` | 403 | Not a member; it doesn't name the organization |
| `MissingRole { role, level }`, `MissingPermission { permission, level, owner_only }` | 403 | A route behind `RequireRole` or `RequirePermission` for a member without it; the message says to ask the owner or an admin, or the owner alone for a permission no role has |
| `Suspended { organization }` | 403 | A member's or a guest's request to a suspended organization, a job of one, or accepting an invitation to one or creating a project in one |
| `AlreadyAMember { organization }`, `AlreadyInvited { email, organization }` | 409 | Duplicate membership or invitation |
| `SeatLimitReached { organization, seats }` | 403 | The plan is full |
| `PlanLimitReached { plan, limit, allowed }` | 403 | A create past a plan's limit, such as `projects` |
| `UnknownPlan { plan, plans }` | 500 | The `plan` setting names a plan the list doesn't have |
| `InvitationExpired`, `InvitationClosed(how)` | 410 | Expired, or accepted, declined or revoked |
| `WrongRecipient { email }` | 403 | An email invitation for another address |
| `LinkCannotBeDeclined` | 409 | `decline()` on a link |
| `InvitationNotFound` | 404 | No invitation has the token |
| `CodeNotFound` | 404 | `find_by_code_or_fail` found no open code: none has it, or it's used up, revoked, declined or expired |
| `OwnerCannotChange { organization }` | 409 | Removing, demoting or overriding the owner |
| `OwnerIsTransferred` | 422 | Giving `Role::Owner` as a role |
| `OwnershipChanged { organization }` | 409 | `transfer_ownership` from a copy whose owner no longer owns the organization; reload it with `Organization::find_or_fail(id)` |
| `NotInOrganization { organization }` | 409 | A project role for a non-member |
| `UnknownRole { role, roles }` | 500 | A role that isn't configured, as an invitation's or a domain's that the application took out. A membership's loads instead, below every role and with no permissions |
| `ProjectsTurnedOff` | 500 | Creating a project with `ORGANIZATION_PROJECTS=false` |
| `NoEmail(type)` | 500 | The user type has no `email` for an email invitation |
| `NoSession` | 500 | `switch_to` or `current_organization` on a route without a session |
| `SessionOfAnotherOrganization` | 403 | A route behind `ScopeSession` or `AuthenticateMember`, or a member's sign-in, with a session bound to another organization, as a session cookie copied to another organization's host |
| `InvalidSetting { key, reason }` | 500 | A setting that doesn't decode as the type asked for |
| `CannotImpersonate { organization }` | 403 | The policy doesn't let the user impersonate the member, or an impersonation reaches another organization |
| `InvalidSlug { slug }` | 422 | A slug, given at a create or a rename, that isn't lowercase letters, digits and dashes |
| `InvalidDomain { domain }` | 422 | Not a host name, such as a URL |
| `DomainNotFound { domain, organization }` | 404 | The organization hasn't added the domain |
| `DomainTaken { domain }` | 409 | Another organization has the domain verified, or verified it at the same moment |
| `DomainNotVerified { domain }` | 409 | `auto_join` of a domain that isn't verified |
| `EmailNotVerified` | 403 | `join` with an unverified address |
| `CannotJoin { organization }` | 403 | The organization doesn't take the address's domain |
| `NotScoped { table }` | 500 | `rls::enable` of a table no scoped model has |
| `AlreadyImpersonating`, `NotImpersonating` | 409 | Impersonating twice, or leaving without one |
| `ProtectedFromImpersonation` | 403 | A route behind `ProtectFromImpersonation` while impersonating |
