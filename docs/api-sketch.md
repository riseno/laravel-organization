# API sketch

## Pass 1

The public API, drafted before the code and kept to it. Changes made while writing the tests:
`execute` takes a closure, since a query built before the tenant is current isn't scoped to it;
`OrganizationPolicy` and `ProjectPolicy` joined the prelude. Names follow Laravel, Jetstream's teams and
laravel-rust: models are `#[model]`s created with `create!`, roles are typed, abilities are
policy methods, errors carry their HTTP status and say what to do next.

The sketches below show the API as shipped in 0.1.0. Changed before it, after the dogfood test:
`execute`'s work returns a `laravel::Result`, as `db::transaction`'s does; an owner's key is
`user.user_id()`, since a user's key may be a `u64`; a queued job runs in its organization through
`InOrganization`; `settings()` reads and `settings_mut()` changes.

## Setup

```rust
// src/app.rs
providers.add(OrganizationServiceProvider::<User>::new());          // migrations, middleware, commands
providers.add(OrganizationServiceProvider::<User>::new()
    .roles([Role::Owner, Role::Admin, BILLING, Role::Member])        // highest first
    .plans(MyPlans));                                                 // seat limits (pass 2: PlanProvider)

// src/models/user.rs
impl HasOrganizations for User {}                                     // one line
```

## Tenants

```rust
let org = create!(Organization { name: "Acme", owner_id: user.user_id() }).await?; // slug "acme"
let project = create!(org.projects() { name: "Website" }).await?;            // slug "website"
org.trash().await?;  org.restore().await?;  org.trashed();                   // soft deletes
```

`Organization` and `Project` are plain `#[model]`s: queries, `update!`, route model binding by
slug (`/{organization}`), and `org.projects()` all work as usual. An app adds a level, such as
`Environment`, with its own model and `impl Tenant for Environment`.

## Members and roles

```rust
org.add_member(&user, Role::Member).await?;
org.update_role(&user, Role::Admin).await?;
org.remove_member(&user).await?;
org.transfer_ownership(&dana).await?;
org.members().await?;                              // Vec<Member>, the owner first
org.members().with_users::<User>().await?;         // each with their user: member.user.name

project.add_member(&user, Role::Admin).await?;     // overrides the org role in this project
project.remove_member(&user).await?;               // back to the org role

user.organizations().await?;
user.role_in(&project).await?;                     // Option<Role>: the override, else the org role
user.has_role_in(&project, Role::Admin).await?;    // that role or a higher one
user.is_member_of(&org).await?;
user.owns(&org);
```

`Role::Owner`, `Role::Admin`, `Role::Member` and `Role::custom("billing")`. An app enum works
through `From<AppRole> for Role`.

## Invitations

```rust
org.invite("dana@example.com").as_role(Role::Admin).send().await?;            // emails a link
let link = org.invite_link().as_role(Role::Member).expires_in(7.days()).create().await?;
link.url();                                                                    // share it: the table keeps only the token's hash

let invitation = Invitation::find_by_token_or_fail(&token).await?;
invitation.accept(&user).await?;                   // Member; checks expiry, recipient, seats
invitation.decline().await?;
invitation.revoke().await?;
org.invitations().filter(Invitation::is_pending()).get().await?;
```

## The current tenant

```rust
route.middleware((Authenticate, IdentifyOrganization)).group(..);   // domain, subdomain, path, header, session
user.switch_to(&org).await?;                       // kept in the session
Organization::current();                           // Option<Organization>
Project::current();
pub async fn show(Current(org): Current<Organization>) { .. }       // fails closed
org.execute(|| async { ..; Ok(()) }).await?;       // run code as the organization (a closure, as
                                                   // spatie's `execute`, so queries build inside it)
```

Views get `organization` and `project`; Inertia pages get them as shared props (`inertia` feature).
A queued job dispatched inside a tenant runs inside it when its `middleware` returns
`InOrganization`, which reloads the tenant on each attempt; its payload carries only the keys.

## Scoped models

```rust
#[belongs_to_organization]   // or #[belongs_to_project]; above #[model]
#[model]
pub struct Invoice { pub id: i64, pub organization_id: i64, pub number: String }

Invoice::scoped().get().await?;                    // the current organization's rows
create!(Invoice { number: "1001" }).await?;        // fills organization_id
user.invoices().filter(Invoice::tenant_scope()).get().await?;
Invoice::without_organization_scope().get().await?;              // every organization's rows
laravel_organization::without_organization_scope(async { .. }).await;
pub async fn show(Scoped(invoice): Scoped<Invoice>) { .. }        // route binding in the tenant
```

`Invoice::all()`, `Invoice::find(id)` and other unscoped reads of a scoped table fail with
`UnscopedQuery` instead of returning other organizations' rows.

## Policies

```rust
user.authorize(OrganizationPolicy::invite, &org).await?;
user.can(ProjectPolicy::update, &project).await?;
```

## Events

`OrganizationCreated`, `OrganizationTrashed`, `OrganizationRestored`, `ProjectCreated`,
`ProjectTrashed`, `ProjectRestored`, `MemberInvited`, `InvitationDeclined`, `InvitationRevoked`,
`MemberJoined`, `MemberRemoved`, `RoleChanged`, `OwnershipTransferred`, `OrganizationSwitched`.

## Commands

```shell
laravel organization:create "Acme" --owner dana@example.com
laravel organization:list
```

# Pass 2

Each feature's API, drafted before its code. Where the code changed it, the note under the
sketch says why.

## Tenant-aware validation rules

```rust
// In an attribute: the framework's `unique` and `exists`, filtered to the current tenant
#[laravel::input]
#[validate(authenticated)]
pub struct StoreInvoice {
    #[validate(required, unique(Invoice::number, filter = Invoice::tenant_scope()))]
    number: String,
    #[validate(required, exists(Customer::id, filter = Customer::tenant_scope()))]
    customer_id: i64,
}

// In a `rules` function: one call each, the framework's `Unique` and `Exists` builders
use laravel_organization::OrganizationRules;      // in the prelude
Rule::unique_in_organization(Invoice::number).ignore(invoice_id)
Rule::exists_in_organization(Customer::id)
```

`OrganizationRules` is implemented for `laravel::validation::Rule`, as the framework's
`DatabaseRules` is, and takes a scoped model's column, so a column of an unscoped model doesn't
compile. A rule without the scope reads the table unscoped, and the guard fails it with
`UnscopedQuery`, whose message names both forms.

## Inserts check the tenant

```rust
acme.execute(|| Invoice::insert(rows)).await;            // Err(UnscopedInsert): no hooks ran
acme.execute(|| db::table("invoices").insert(row)).await; // Err(UnscopedInsert)
acme.execute(|| create!([Invoice { number: "1" }, Invoice { number: "2" }])).await?; // filled in
without_organization_scope(Invoice::insert(rows)).await?; // on purpose, naming each organization_id
Invoice::insert(rows).await?;                             // outside any tenant, as a seeder
```

`#[model]` generates `insert` itself and runs no hook for it, and the guard sees placeholders, not
the bound values, so it can neither fill in nor check the column. It refuses instead: an insert of
a scoped table passes only right after the model's `creating` hook checked it, as `create!`'s
does, inside `without_organization_scope`, or with no tenant of its level current.

## Settings and feature flags

```rust
// Settings: the `settings` JSON column, by dot path, typed by what you read it as
let currency: Option<String> = acme.settings().get("billing.currency")?;
let seats: u32 = acme.settings().get_or("billing.seats", 5)?;
acme.settings().has("billing.currency");
acme.settings_mut().set("billing.currency", "EUR").await?;   // saves the organization
acme.settings_mut().forget("billing.currency").await?;
let billing: Billing = acme.settings().get("billing")?.unwrap_or_default();   // a struct of your own
website.settings_mut().set("theme", "dark").await?;          // projects too

// Feature flags: the framework's, with organizations and projects as scopes
#[flag]
pub fn new_billing(organization: &Organization) -> bool { !organization.personal }

acme.features().active(features::new_billing).await?;
acme.features().activate(features::new_billing).await?;  // Acme only
Organization::current().features().active(features::new_billing).await?; // none current: a guest
```

`settings()` reads what the model holds from `&self`, and `settings_mut()` takes `&mut self`,
since `set` and `forget` save the model. A value that doesn't decode as the type asked for fails
with `InvalidSetting`, naming the key. Flags store under `Organization|{id}` and `Project|{id}` in
the application's `FEATURE_STORE`, as a team's do in the framework's guide: `ScopeKey` keeps
organizations apart, so no custom store is needed.

## Plans

```rust
// Plans in a list: an organization's is the one its `plan` setting names, else the first
OrganizationServiceProvider::<User>::new().plans([
    Plan::new("free").seats(3).max("projects", 1),
    Plan::new("pro").seats(25).max("projects", 20),
]);
acme.settings_mut().set("plan", "pro").await?;

// Or a provider of your own, such as one that reads the billing tables
#[async_trait]
impl PlanProvider for Billing {
    async fn plan(&self, organization: &Organization) -> laravel::Result<Plan> { .. }
}

let plan = acme.plan().await?;
plan.name;                        // "free"
plan.limit("projects");           // Some(1); None for no limit
plan.allows("projects", 2);       // false
plan.authorize("projects", 2)?;   // Err(PlanLimitReached { plan, limit, allowed }), as a Gate does
plan.limit("seats");              // what `.seats(3)` set
```

The package enforces seats where members join (invitations, links, `add_member`) and `projects`
where projects are created or restored. An application checks its own limits with
`authorize`, as `acme.plan().await?.authorize("invoices", count + 1)?`.
`PlanProvider::seats` from pass 1 becomes `plan`; `Unlimited` stays the default.

## Lifecycle

```rust
acme.suspend().await?;                  // IdentifyOrganization refuses it: 403 "Acme is suspended..."
acme.unsuspend().await?;
acme.suspended();                       // bool

acme.trash().await?;                    // purged ORGANIZATION_PURGE_AFTER_DAYS (30) days later
acme.restore().await?;                  // before then
acme.purge().await?;                    // now: the organization and every scoped row of it

let json = acme.export().await?;                              // every scoped row, by table
acme.export().store("exports/acme.json").await?;              // and writes it to the default disk
acme.export().disk("s3").await?;                              // or another, at exports/acme.json
```

```shell
laravel organization:purge              # scheduled daily: purges those trashed past the grace period
```

Events: `OrganizationSuspended`, `OrganizationUnsuspended`, `OrganizationPurged`,
`OrganizationExported` (with `disk` and `path`), next to `OrganizationTrashed` and
`OrganizationRestored`.

The suspended page is the framework's `403` page, which shows the error's message, so it reads
the same in MiniJinja and Inertia apps and `errors/403.html` restyles it. `purge` deletes the
scoped models' rows itself, project models' first, retrying a table another one's foreign key
holds up, so tables without `cascade_on_delete` go too; the export serializes each row through
its model, so `#[serde(skip)]` columns stay out.

## Scoping beyond the database

```rust
// Cache: keys under `organization:{id}:` in the default store, or another
acme.cache().put("stats", &stats, 10.minutes()).await?;
laravel_organization::cache()?.remember("stats", 10.minutes(), async || compute().await).await?; // current
acme.cache().store("redis").get::<Stats>("stats").await?;

// Storage: paths under `organizations/{id}/` on the default disk, or another
acme.storage().put("invoices/1001.pdf", pdf).await?;
laravel_organization::storage()?.get("invoices/1001.pdf").await?;              // current
acme.storage().disk("s3").url("logo.png").await?;
acme.storage().files("invoices").await?;           // ["invoices/1001.pdf"], relative to the organization

// Broadcasting: channels under `organizations.{slug}`, members only
channel.organizations();                           // in routes/channels.rs: authorizes `organizations.{organization}` and `organizations.{organization}.{name}`
acme.channel("invoices")?;                         // Channel::private("organizations.acme.invoices"), for broadcast_on
acme.broadcast("invoices").send("invoice.paid", json!({ .. })).await?;
#[event(broadcast(private = "organizations.{organization}.invoices"))]   // an event with `pub organization: Organization`

// Logs and traces: `organization_id` and `project_id` in the context of every line,
// and an `organization` span around the request and `execute`
```

The cache and storage wrappers fail closed: `cache()` and `storage()` with no organization current
fail with `NoCurrentOrganization`. Defaults stay on for code that means to share (the package's
own locks, for one), so scoping is a call, not a global switch that would split a lock taken from
two organizations. Paths can't leave the prefix: the framework refuses `..` segments.

## Impersonation and the audit log

```rust
use laravel_organization::Impersonate;                  // in the prelude; on the framework's `Auth<U>`

auth.impersonate(&acme, &dana).await?;     // OrganizationPolicy::impersonate decides; audited
auth.leave_impersonation().await?;         // back to the admin; audited
laravel_organization::impersonation();     // Option<Impersonation>: who, as whom, where
route.post("/impersonation/leave", leave_impersonation::<User>);   // the banner's form posts here

{% include "organization::impersonation" %}   // the banner, in a layout; views get `impersonation`

// Every sensitive action, newest last: impersonation started and stopped, role changes,
// ownership transfers, removals
acme.audit().get().await?;                 // Vec<Audit>: action, actor_id, target_id, details, ip, created_at
acme.audit().filter(Audit::action.eq("role.changed")).get().await?;
```

`OrganizationPolicy::impersonate(user, (&organization, &member))`: an admin, or the owner, may
impersonate a member whose role is below theirs, never the owner or themselves, and only inside
that organization. `impersonate` checks it itself, so a route can't forget to. The actor is the
user `IdentifyOrganization` signed in, and the IP the request's; an action taken while
impersonating records the impersonator in `details.impersonated_by`. `Audit` was drafted as a
scoped model; it's a plain one in the central database (see the note under A database for each
organization), and the export and the purge take its rows with the rest.

## Custom domains

```rust
let mut domain = acme.domains().add("app.acme.com").await?; // Domain, unverified
let record = domain.txt_record();                           // publish: record.name TXT record.value
//   _laravel-organization.app.acme.com  TXT  "laravel-organization-verification=4f9c.."
domain.verify().await?;                                      // bool: the TXT record is there
acme.domains().verify("app.acme.com").await?;                // the same, by name
acme.domains().all().await?;                                 // Vec<Domain>, `verified()` on each
acme.domains().remove("app.acme.com").await?;

OrganizationServiceProvider::<User>::new().dns(MyDns);       // a `Dns` of your own; `SystemDns` by default
```

```shell
laravel organization:verify-domains     # scheduled daily: checks every domain again
```

Only a verified domain resolves in the `domain` resolver; the `organizations.domain` column of
pass 1 goes, its values kept as unverified domains, since nothing checked them. A domain may be
added by several organizations, so a squatter can't block its owner, but only one may have it
verified: verifying one another holds fails with `DomainTaken` until that one's record is gone.
The daily check unverifies a domain whose record is gone, and keeps it as it is when the lookup
itself fails. Events: `DomainVerified`, `DomainUnverified`. `Dns` is one method,
`async fn txt(&self, name: &str) -> Result<Vec<String>>`, backed by hickory-resolver.

## Joining by email domain

```rust
acme.auto_join("acme.com").await?;                                   // members may join, as Role::Member
acme.auto_join("acme.com").as_role(BILLING).at_signup().await?;      // and join by themselves
acme.stop_auto_join("acme.com").await?;

user.joinable_organizations().await?;      // Vec<Organization>: by the user's verified email
user.join(&acme).await?;                   // Member; checks the email, the domain, the seats
```

The domain must be one of the organization's verified custom domains: otherwise any organization
could claim `gmail.com` and collect its users. `auto_join` fails with `DomainNotVerified` naming the
fix. The user's address must be verified too, through `HasOrganizations::email_verified`, which
reads the `email_verified_at` column of the framework's `MustVerifyEmail` by default. `at_signup`
joins a user when their verified address appears: created verified, or verified later, which the
framework's `Updated<User>` of `email_verified_at` tells. A full plan skips the join, as a full plan
refuses `join` with `SeatLimitReached`.

## PostgreSQL row-level security

```rust
// A migration: ENABLE and FORCE row-level security on a scoped model's table, with a policy on
// its tenant column; nothing on MySQL and SQLite, so one migration serves every database
laravel_organization::rls::enable(tx, "invoices").await?;
laravel_organization::rls::disable(tx, "invoices").await?;

// src/app.rs: run each request behind IdentifyOrganization in a transaction that sets
// `laravel_organization.organization_id` with set_config(.., true), the same as SET LOCAL
OrganizationServiceProvider::<User>::new().row_level_security()
```

The framework has no hook that runs SQL when a pooled connection is checked out or before a
query: `before_executing` is synchronous, and `init_sql` runs once per physical connection. A
transaction is the one place a package can pin a connection and scope a setting to it, and
`SET LOCAL` ends with the transaction, so a connection returns to the pool without a tenant. The
policy lets every row through when no tenant is set, so commands, jobs, migrations and the purge
work as before, and the guard stays the first line. The upstream hook it needs is in
`docs/scoping.md`.

## A database for each organization

```rust
laravel::db::migrations!(fn tenant_migrations = "database/tenant");

providers.add(OrganizationServiceProvider::<User>::new().isolation(
    DatabasePerOrganization::new().migrations(tenant_migrations()),
));
// optional: .database(|organization| format!("acme_{}", organization.id))

laravel_organization::central(|| async { User::find(id).await }).await?;   // the central database, from a tenant's code
```

```shell
laravel organization:migrate [--organization acme]   # each organization's database: created if missing, migrated
```

An organization's database, `{database}_organization{id}` on the default connection's server, is created and
migrated when the organization is, and dropped when it's purged. Requests behind
`IdentifyOrganization` and `execute` run with it as their default connection, registered at
runtime as `organization_{id}`. It holds the application's scoped models' tables; the central
database keeps users, the package's tables (projects too) and the framework's, and the package's
own queries go there. The guard is off, since each database has one organization's rows.

Changed while writing it: projects stay central. A model remembers the connection it was read
from, and its relations follow it, so `create!(acme.projects() { .. })` from a central `acme`
goes to the central database whatever the default; projects there keep that working.
`Domain` and `Audit` became plain models for the same reason: the domain resolver reads them
before any organization is current.

`Isolation` gains `create_database`, `migrate` and `drop_database`, which `SharedDatabase` leaves
empty, and `connection` becomes async. The framework adds connections at runtime
(`DatabaseManager::add_connection`), so connections needn't be named in config; what it lacks is a
way to keep a model on the central connection while the default is a tenant's.

# 0.2

Each feature's API, drafted before its code, as in pass 2.

## Permissions per role

```rust
// src/app.rs: each role's permissions, beside the roles; the owner has every one
OrganizationServiceProvider::<User>::new()
    .roles([Role::Owner, Role::Admin, BILLING, Role::Member])
    .permissions(Role::Admin, ["*"])
    .permissions(BILLING, ["invoices:*", "plan:update"])
    .permissions(Role::Member, ["invoices:view", "tasks:create"]);

dana.has_permission_in(&acme, "invoices:update").await?;   // bool, by Dana's role in Acme
dana.has_permission_in(&website, "tasks:create").await?;   // by her role in Website: its override, else inherited
dana.permissions_in(&website).await?;                       // Vec<String>: ["invoices:view", "tasks:create"]; the owner's ["*"]

// A policy of the application's
#[policy]
impl TaskPolicy {
    pub async fn create(user: &User, project: &Project) -> laravel::Result<bool> {
        user.has_permission_in(project, "tasks:create").await
    }
}

// Route middleware, behind IdentifyOrganization: by the role in the current project, else the organization
route.middleware((Authenticate, IdentifyOrganization)).group(|route| {
    route.get("/settings", settings).middleware(RequireRole(Role::Admin));     // admin or higher
    route.put("/invoices/{invoice}", update).middleware(RequirePermission("invoices:update"));
});
// 403 MissingRole { role, level }: "This page needs the `admin` role, or a higher one, in this organization. .."
// 403 MissingPermission { permission, level }
```

Jetstream's `Jetstream::role('editor', 'Editor', ['read', 'create'])` and
`$user->hasTeamPermission($team, 'server:create')`, and spatie's `hasPermissionTo` and its `role:`
and `permission:` middleware, in this package's words: `.permissions(role, [..])` sits beside
`.roles([..])` and takes an application enum through `From<AppRole> for Role`, as `.roles` does.
A permission is a string whose parts are separated by `:`; a `*` part stands for any one part, and
a last `*` for all the rest, so `invoices:*` covers `invoices:update`, `*:create` covers each
`..:create` (Jetstream's form), and `*` every permission. A role has the permissions listed for it,
not those of the roles below it, as in Jetstream. Without `.permissions(..)`, only the owner has
any, so an application that never lists them behaves as before: nothing checked them. A list for a
role `.roles` doesn't have, for `Role::Owner`, or with an empty part stops the application from
booting, as a role list without the owner does. The package's own `OrganizationPolicy` and
`ProjectPolicy` keep checking roles. `RequireRole` asks for a role or a higher one, as
`has_role_in` does.

# 0.3: a database for each organization, ready for production

Drafted before the code, for reqit's port from stancl/tenancy's multi-database mode. Each part
grows the existing `DatabasePerOrganization` mode; `SharedDatabase` apps see no change.

The sketches below show the API as built. Changed while writing it: SQLite's migrate lock is a
`.lock` file beside each organization's file, not a lock in the process, since
`organization:migrate` runs in a process of its own beside the server's listener; the PostgreSQL
and MySQL locks are named after the organization's database, not its id, and PostgreSQL's is
`pg_advisory_xact_lock`. `NotInOrganizationDatabase` is a `500`, a bug in the code that no member
can fix. The guard knows a query's table, not its model, so an organization's table can't be named
as a central one the app still queries: `users`, with a central `User`, stops the boot, and the
members' model is on `members`. The guard counts a table where a statement names it (after
`from`, `join`, `into`, `update` or `using`, or qualifying a column), and lets through connections
made with `db::manager().connect(..)`, as migrations run on, and `without_organization_scope`. The
members' guard is a `RequestGuard` of the app's own behind `Authenticate::via::<Members>()`. An
organization's export has its `#[in_organization_database]` tables.

Changed by the dogfood test: organizations' databases are `{database}_organization{id}`, since
`{database}_{id}` is the name of a framework test copy, and under `refresh_database`
`{copy}_organization{id}` whatever `.database(..)` says, dropped by the next test on the copy.
Pools start at 1 connection, not 3, and a server warns at boot when its pools could pass the
database's `max_connections`. A framework store's table the app uses stops the boot too, as
the queue's `jobs`. `central` is in the prelude.

## Setup, pools and stores

```rust
// src/app.rs
laravel::db::migrations!(fn tenant_migrations = "database/tenant");

providers.add(OrganizationServiceProvider::<User>::new().isolation(
    DatabasePerOrganization::new()
        .migrations(tenant_migrations())
        .seeder(tenant)                                            // a #[seeder] fn: each new organization's database
        .database(|organization| format!("tenant_{}", organization.id))
        .pool(|pool| pool.max_connections(5)),                     // each starts at 1 connection, closed after 60 s unused
));
```

- **Each organization's pool is small:** 1 connection, closed after 60 seconds unused, on every
  server, whatever the central pool's size. `.pool(|pool| ..)` starts from that and takes the
  framework's `ConnectionConfig` builder. So a server holds one for each organization it served
  in the last minute, beside the central pool; with many organizations active at once, put
  PgBouncer in transaction mode in front of PostgreSQL. A reader or writer of the central
  connection given by URL (`DB_WRITE_URL`, a URL in `DB_READ_HOSTS`) names the organization's
  database too; before, it named the central one.
- **The framework's database stores stay central:** the provider points every database store
  that names no connection at the central one: the cache and its locks, the queue, failed jobs,
  batches, feature flags, workflows and database sessions. A connection the environment
  (`DB_CACHE_CONNECTION` and the rest) or the app's `with_config` names stays. A section the app
  builds itself (`#[config::section] fn cache(..)`) replaces the provider's, so its stores name
  their own connection. So seats, `on_one_runner`, jobs and flags work across servers and
  organizations with nothing to set.
- **`row_level_security()` with `DatabasePerOrganization` stops the app from booting:** each
  organization's database holds its rows alone, and the policy would only cost a transaction per
  request.

## Migrations and seeding

```shell
laravel organization:migrate [--organization acme] [--seed] [--parallel 4]
```

- Creates each missing database, runs its pending migrations, and with `--seed` its seeder; four
  organizations at a time with `--parallel 4`.
- **One server at a time per organization:** each organization's create, migrate and seed run under
  a lock on the central database, so deploy hooks on every pod, or a cron during a deploy, can run
  it at once. PostgreSQL takes `pg_advisory_xact_lock`, MySQL `GET_LOCK`, each on a connection of its
  own that ends with the lock; SQLite a `.lock` file beside the organization's. Not the database cache's
  lock, which deadlocks on MySQL when servers replace an expired row at once. The listener that
  creates a new organization's database takes the same lock.
- **It goes on past a failure:** the rest are migrated, then it exits non-zero, naming each
  organization that failed and why.
- **`.seeder(tenant)`** takes a `#[seeder]` function, which runs in a transaction on a new
  organization's database after its migrations, and on every organization's with `--seed`, so it
  must be safe to run again (`first_or_create`).

## Queued jobs on several workers

```rust
#[derive(Queueable)]
pub struct SendReport {
    pub report_id: i64,          // a key, read in `handle` once `InOrganization` switched the database
}
```

- `queue:work` registers every organization's connection when it starts, and again every minute
  (a tick on workers), and the process that creates an organization registers its own.
  Registering opens nothing.
- A job that carries a model stores the connection it was read from, `organization_{id}`, and the
  worker reads the model again from it before the job's middleware runs. So a job carrying a model
  of an organization created in the last minute can still fail on another worker, which hasn't
  registered it yet: jobs carry keys, as they already must in the shared mode. (A framework hook
  that resolves unknown connection names would end this; it's in the framework list, not filed.)

## Routes before sign-in, and members in each organization's database

```rust
// Login, SSO and metadata: the organization from the host, header or path, without a user
route.middleware(IdentifyOrganization::guests()).group(|route| {
    route.get("/login", login_form);
    route.post("/login", login).middleware(ScopeSession);
    route.get("/saml/metadata", metadata);
});

// The app's members, in each organization's database, behind a guard of the app's own
route
    .middleware((IdentifyOrganization::guests(), ScopeSession, Authenticate::via::<Members>()))
    .group(|route| { /* .. */ });

pub async fn login_form(Current(organization): Current<Organization>) { /* .. */ }
```

- **`IdentifyOrganization::guests()`** finds the organization as `IdentifyOrganization` does, by
  domain, subdomain, path or header, but not the session's, and asks for no user or membership.
  It makes it current, so `Current<Organization>`, views, Inertia props and log lines get it, and
  runs the rest of the request on its database. A name that matches no organization, or a trashed
  one, is a `404` (`OrganizationNotFound`), and so is no name at all (`NoOrganizationNamed`); a suspended
  organization is the `403` `Suspended`. `IdentifyOrganization` alone keeps working as it does,
  as `InOrganization` did when it gained options.
- **`ScopeSession`**, after either `IdentifyOrganization`, as stancl's `ScopeSessions`: the first
  request through it binds the session to the current organization (the login route, so a signed-in
  member's session is bound), and a session bound to another organization is refused with the new
  `403` `Error::SessionOfAnotherOrganization` ("This session is for another organization. Sign in
  here again."). A member's id names a row in one organization's database alone, so a session
  copied to another subdomain can't sign in as the member with that id there. Routes of central
  users, who switch organizations in one session, don't use it.

## Tables only in each organization's database

```rust
#[in_organization_database]
#[model]
pub struct Member {              // reqit's tenant users, on `members`: a plain model, no organization_id
    pub id: i64,
    pub email: String,
}

Member::query().get().await?;                // in a request or execute: the organization's members
central(|| Member::query().get()).await?;    // Err(NotInOrganizationDatabase { table: "members" })
```

- A query of an organization's table on the central connection fails rather than read the central
  table of the same name, which `users` would be: `NoCurrentOrganization` outside any organization
  (a job without `InOrganization`, a command without `execute`), and the new
  `NotInOrganizationDatabase { table }`, a `500`, inside `central` or on another organization's
  connection.
- Organization tables are those of models with `#[in_organization_database]` above `#[model]`,
  and in this mode the scoped models', `#[belongs_to_organization]` and `#[belongs_to_project]`.
  The guard reads each statement's tables and connection in `before_executing`, as the shared
  mode's does.

## Upgrading to 0.3

- Organizations' pools are 1 connection, not the central pool's size: size them with `.pool(..)`.
- Organizations' databases are `{database}_organization{id}`, not 0.2's `{database}_{id}`: rename
  them, or keep the old names with `.database(..)`.
- The database stores name the central connection: an app that wants one in each organization's
  database sets its connection back to `None` in `with_config`.
- Remove `.row_level_security()` from an app with `DatabasePerOrganization`.
- `organization:migrate` goes on past a failing organization and exits non-zero at the end.
- A query of an organization's table on the central connection fails where it read the central
  table.
- `IdentifyOrganization` is a struct with a constant of the same name, so a pattern or literal of
  the unit struct uses the constant.
- An organization's table named as the user model's, one of the package's or a framework store's
  that the app uses stops the boot.
