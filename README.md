# laravel-organization

SaaS accounts and tenancy for [Laravel Rust](https://laravel.com/rust): organizations and their projects, members with roles that projects inherit, invitations by email or link, the current organization from the domain, subdomain, path, header or session, and models whose rows belong to it. Tenants share one database; a query of a scoped model that forgets the scope fails instead of returning another organization's rows.

Requires Rust 1.99 or newer and `laravel-rust` 0.3.0.

## At a glance

```rust
// Set up: src/app.rs and src/models/user.rs
providers.add(OrganizationServiceProvider::<User>::new());
impl HasOrganizations for User {}

// Organizations and projects are models
let acme = create!(Organization { name: "Acme", owner_id: user.id }).await?;  // slug "acme"
let website = create!(acme.projects() { name: "Website" }).await?;

// Members and roles: Owner, Admin, Member, or your own
acme.add_member(&dana, Role::Member).await?;
acme.update_role(&dana, Role::Admin).await?;
website.add_member(&sam, Role::Admin).await?;        // overrides Sam's role in this project
user.has_role_in(&website, Role::Admin).await?;      // that role or higher, inherited unless overridden
acme.transfer_ownership(&dana).await?;
acme.remove_member(&sam).await?;

// Plans: seats and limits
providers.add(OrganizationServiceProvider::<User>::new().plans([Plan::new("free").seats(3).max("projects", 1)]));
acme.plan().await?.allows("projects", 2);            // false; .limit("projects") is Some(1)
acme.plan().await?.authorize("invoices", n)?;        // Err(PlanLimitReached), as a Gate does

// Invitations
acme.invite("lee@example.com").as_role(Role::Admin).send().await?;
let link = acme.invite_link().expires_in(7.days()).create().await?;   // link.url()
Invitation::find_by_token_or_fail(&token).await?.accept(&user).await?;
acme.auto_join("acme.com").as_role(Role::Member).at_signup().await?;   // a verified domain's verified addresses
user.join(&acme).await?;                             // and user.joinable_organizations()

// The current organization
route.middleware((Authenticate, IdentifyOrganization)).group(|route| { /* .. */ });
user.switch_to(&acme).await?;                        // kept in the session
Organization::current();                             // Option<Organization>
pub async fn show(Current(org): Current<Organization>) { /* .. */ }
acme.execute(|| Invoice::scoped().get()).await?;     // in a command, job or test

// A database for each organization, made, migrated and dropped with it
providers.add(OrganizationServiceProvider::<User>::new().isolation(DatabasePerOrganization::new().migrations(tenant_migrations())));
central(|| User::find(id)).await?;                      // the central database, from an organization's request
// laravel organization:migrate [--organization acme]

// Custom domains, verified by a TXT record
let domain = acme.domains().add("app.acme.com").await?;   // publish domain.txt_record()
acme.domains().verify("app.acme.com").await?;        // then the `domain` resolver names Acme

// Lifecycle
acme.suspend().await?;  acme.unsuspend().await?;      // suspended: IdentifyOrganization's 403 page
acme.trash().await?;                                 // purged by the daily organization:purge after 30 days
let json = acme.export().store("exports/acme.json").disk("s3").await?;

// Settings and feature flags
acme.settings().set("billing.currency", "EUR").await?;
let currency: Option<String> = acme.settings().get("billing.currency")?;
acme.features().active(features::new_billing).await?;    // #[flag] fn new_billing(org: &Organization)

// Scoped models
#[belongs_to_organization]                           // or #[belongs_to_project]
#[model]
pub struct Invoice { pub id: i64, pub organization_id: i64, pub number: String }

Invoice::scoped().get().await?;                      // the current organization's rows only
create!(Invoice { number: "1001" }).await?;          // organization_id filled in
user.invoices().filter(Invoice::tenant_scope());     // a relation, in the tenant
pub async fn show(Scoped(invoice): Scoped<Invoice>)  // route binding, in the tenant
Invoice::without_organization_scope().get().await?;  // every organization's, on purpose
Invoice::all().await?;                               // Err(UnscopedQuery): forgot the scope
Invoice::insert(rows).await?;                        // Err(UnscopedInsert): runs no hooks; create!([..]) does
laravel_organization::rls::enable(tx, "invoices").await?;   // PostgreSQL's own check, in a migration
providers.add(OrganizationServiceProvider::<User>::new().row_level_security());

// Validation within the organization
#[validate(required, unique(Invoice::number, filter = Invoice::tenant_scope()))]
Rule::unique_in_organization(Invoice::number).ignore(id);   // in a `rules` function
Rule::exists_in_organization(Customer::id);

// Beyond the database: the cache, files, broadcast channels, logs
acme.cache().put("stats", &stats, 10.minutes()).await?;  // laravel_organization::cache()? for the current one
acme.storage().put("invoices/1001.pdf", pdf).await?;     // organizations/{id}/invoices/1001.pdf
channel.organizations();                             // routes/channels.rs: organizations.{slug}[.{name}], members only
acme.broadcast("exports").send("export.progress", json!({ "percent": 75 })).await?;
// log lines carry organization_id and project_id

// Impersonation and the audit log
auth.impersonate(&acme, &dana).await?;                   // as OrganizationPolicy::impersonate allows
auth.leave_impersonation().await?;                       // or route.post("/impersonation/leave", leave_impersonation::<User>)
{% include "organization::impersonation" %}              // the banner, while it lasts
acme.audit().get().await?;                           // impersonations, role changes, transfers, removals

// Policies, events, commands
user.authorize(OrganizationPolicy::invite, &acme).await?;
// OrganizationCreated, ProjectCreated, MemberInvited, MemberJoined, RoleChanged, OwnershipTransferred, ...
// laravel organization:create "Acme" --owner dana@example.com     laravel organization:list
```

`docs/api.md` lists every public type and method, and `docs/decisions.md` the design decisions, the limits and what's next.

- [Installation](#installation)
- [Organizations and projects](#organizations-and-projects): [settings and feature flags](#settings-and-feature-flags), [suspending, purging and exporting](#suspending-purging-and-exporting)
- [Members and roles](#members-and-roles)
- [Invitations](#invitations): [joining by email domain](#joining-by-email-domain), [plans](#plans)
- [The current organization](#the-current-organization): [custom domains](#custom-domains)
- [Scoped models](#scoped-models): [validation](#validation), [how the scope is enforced](#how-the-scope-is-enforced), [row-level security](#row-level-security)
- [Beyond the database](#beyond-the-database): the cache, files, broadcasts and logs
- [Impersonation and the audit log](#impersonation-and-the-audit-log)
- [Policies](#policies), [events](#events), [commands](#commands), [configuration](#configuration)
- [Testing](#testing)
- [Trying it out](#trying-it-out)
- [A database for each organization](#a-database-for-each-organization)
- [Limits and upstream hooks](#limits-and-upstream-hooks)

## Installation

```toml
[dependencies]
laravel-organization = { git = "https://github.com/riseno/laravel-organization" }
```

The default `database` feature is the whole package: organizations live in the database, through the application's driver, such as `laravel-rust`'s `database-postgres`. The `inertia` feature shares the current organization and project with Inertia pages.

Register the provider with your user model in `src/app.rs`, implement `HasOrganizations` for the model, then run `migrate`:

```rust
use laravel_organization::OrganizationServiceProvider;

.with_providers(|providers| {
    providers.add(OrganizationServiceProvider::<User>::new());
})
```

```rust
// src/models/user.rs
impl laravel_organization::HasOrganizations for User {}
```

The provider adds the `organizations`, `projects`, `memberships` and `invitations` tables, the `organization:*` commands, the invitation email's view, and the guard that fails unscoped queries. `use laravel_organization::prelude::*;` brings the traits and types into scope.

## Organizations and projects

`Organization` and `Project` are `#[model]`s, so `create!`, `update!`, queries and route model binding work as for your own models. Each has a name, a slug made from the name, an owner, `settings` (a JSON object), soft deletes and timestamps:

```rust
use laravel::model::create;
use laravel_organization::prelude::*;

let acme = create!(Organization { name: "Acme", owner_id: user.id }).await?;
let website = create!(acme.projects() { name: "Website" }).await?;

assert_eq!((acme.slug.as_str(), website.slug.as_str()), ("acme", "website"));
assert_eq!(website.owner_id, user.id); // the organization's owner unless the create names one
```

A slug is unique: among organizations for an organization, within its organization for a project. A taken one gets `-2`, `-3` and so on. Route model binding finds both by slug, as in `/{organization}/projects/{project}`.

`trash()` soft deletes and `restore()` brings back; a trashed organization resolves to no request and lists in no user's organizations. `delete()` removes the row and, through foreign keys, everything that belongs to it. `OrganizationCreated` and `ProjectCreated` follow every create.

### Suspending, purging and exporting

```rust
acme.suspend().await?;      // its requests get a 403 page: "Acme is suspended. Ask its owner, or support, .."
acme.unsuspend().await?;
acme.suspended();           // bool

acme.trash().await?;        // the daily organization:purge purges it after ORGANIZATION_PURGE_AFTER_DAYS (30)
acme.restore().await?;      // before then
acme.purge().await?;        // now

let export = acme.export().await?;                   // JSON: every row of Acme, keyed by table
acme.export().store("exports/acme.json").await?;     // written to the default disk too
acme.export().disk("s3").await?;                     // or to another, at exports/acme.json
```

`IdentifyOrganization` refuses a suspended organization's members with the framework's `403` page, which shows the error's message, so it reads the same with MiniJinja and Inertia; `resources/views/errors/403.html` restyles it. Someone who isn't a member gets `NotAMember`, as before, and doesn't learn that it's suspended.

`purge` deletes the organization with its memberships, invitations, projects and every scoped model's rows, project models' first. A scoped table doesn't need `cascade_on_delete`: a table whose rows another table's foreign key holds up is purged again after that one. The provider schedules `organization:purge` daily, on one runner, for organizations trashed longer ago than the grace period.

The export is the organization, its `memberships` and `invitations`, and each scoped model's table, every row serialized through its model, so `#[serde(skip)]` columns, such as an invitation's token hash, stay out. `OrganizationSuspended`, `OrganizationUnsuspended`, `OrganizationPurged` and `OrganizationExported` follow each.

### Settings and feature flags

`settings()`, from `HasSettings` in the prelude, reads and changes the `settings` column by dot path, as the type you ask for, a struct of your own too:

```rust
acme.settings().set("billing.currency", "EUR").await?;          // saves the organization
let currency: Option<String> = acme.settings().get("billing.currency")?;
let seats: u32 = acme.settings().get_or("billing.seats", 5)?;
let billing: Billing = acme.settings().get("billing")?.unwrap_or_default();
acme.settings().has("billing.currency");
acme.settings().forget("billing.currency").await?;
website.settings().set("theme", "dark").await?;                 // a project's own
```

`settings()` borrows the model mutably, since `set` and `forget` save it. A value that doesn't decode as the type asked for fails with `InvalidSetting`, naming the key.

Organizations and projects are scopes for the framework's feature flags, as a team is in its guide: a `#[flag]` that takes `&Organization` is checked and changed per organization, and kept as `Organization|{id}` in the application's `FEATURE_STORE`:

```rust
#[flag]
pub fn new_billing(organization: &Organization) -> bool {
    !organization.personal
}

acme.features().active(features::new_billing).await?;
acme.features().activate(features::new_billing).await?;             // Acme only
Organization::current().features().active(features::new_billing).await?; // no organization: a guest
```

### Levels

Organizations, then projects, by default. An application that needs only organizations sets `ORGANIZATION_PROJECTS=false`: the `projects` table isn't created, requests don't name a project, and creating one fails with `ProjectsTurnedOff`.

A level of your own below projects, such as environments, is a model with the tenant columns that belongs to the project and implements `Tenant`:

```rust
#[belongs_to_project]                 // its rows belong to the current project
#[model(route_key = "slug")]
pub struct Environment {
    pub id: i64,
    pub organization_id: i64,
    pub project_id: i64,
    pub owner_id: i64,
    pub name: String,
    pub slug: String,
    #[default]
    pub settings: serde_json::Value,
    pub deleted_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Tenant for Environment {
    const LEVEL: &'static str = "environment";

    fn organization_id(&self) -> i64 { self.organization_id }
    fn owner_id(&self) -> i64 { self.owner_id }
    fn parents(&self) -> Vec<(&'static str, i64)> {
        vec![(Project::LEVEL, self.project_id), (Organization::LEVEL, self.organization_id)]
    }
}

production.add_member(&dana, Role::Admin).await?;  // overrides the project's role, here only
dana.role_in(&production).await?;                 // else the project's, else the organization's
Environment::scoped().get().await?;               // the current project's environments

// GET /{organization}/projects/{project}/environments/{environment}
pub async fn show(Scoped(environment): Scoped<Environment>) -> String { environment.name }
```

Its creates name `organization_id`, which `#[belongs_to_project]` doesn't fill in; `project_id` comes from the current project. Roles inherit into it as they do into projects, and `Scoped<Environment>` finds it within the request's project, so another project's environment is a `404`.

## Members and roles

The owner is `owner_id`. Everyone else is a member with a role, which projects inherit unless a project overrides it:

```rust
acme.add_member(&dana, Role::Member).await?;
website.add_member(&dana, Role::Admin).await?; // an override, in this project only

dana.role_in(&acme).await?;            // Some(Role::Member)
dana.role_in(&website).await?;         // Some(Role::Admin)
dana.has_role_in(&docs, Role::Admin).await?; // false: Docs inherits Member

website.remove_member(&dana).await?;   // back to Member in Website
acme.remove_member(&dana).await?;      // out of Acme and its projects
```

`has_role_in` asks for a role or a higher one, by the order of the roles. `members()` lists everyone with their role there, the owner first, and whether the role is inherited. `user.organizations()` lists what the user owns or belongs to, `user.is_member_of(&tenant)` and `user.owns(&org)` answer the obvious.

The owner can't be removed, demoted or overridden; `acme.transfer_ownership(&dana)` makes a member the owner, and the previous owner becomes the highest role below owner. A project role needs the user in the organization first.

The roles are `Role::Owner`, `Role::Admin` and `Role::Member` by default. List your own, highest first:

```rust
const BILLING: Role = Role::custom("billing");

OrganizationServiceProvider::<User>::new().roles([Role::Owner, Role::Admin, BILLING, Role::Member])
```

An enum of your own works too, through `From<YourRole> for Role`. A role that isn't listed is refused with `UnknownRole`, and so is a list without `Role::Owner`, when the application starts.

## Invitations

An email invitation is for one address and used once; a link is for whoever holds it, until it expires or is revoked:

```rust
acme.invite("dana@example.com").as_role(Role::Admin).invited_by(&taylor).send().await?;
let link = acme.invite_link().as_role(Role::Member).expires_in(7.days()).create().await?;
let url = link.url();
```

The database keeps only a SHA-256 of each invitation's token. `send()` and `create()` return a `NewInvitation`, which, like Sanctum's `NewAccessToken`, holds the token once, as `plain_text_token` and in `url()`, and dereferences to the stored `Invitation`. Show or email it then; it can't be read back later. `Invitation::find_by_token` hashes what it's given, and a lost link is replaced with a new one.

`send` emails the link with the `organization::mail.invitation` view, on `laravel::mail`; put your own at `resources/views/vendor/organization/mail/invitation.html`. Invitations last `ORGANIZATION_INVITATION_LIFETIME` minutes, 7 days by default, and their URL is `ORGANIZATION_INVITATION_URL` with the token, `/invitations/{token}` by default. Route that page to a handler that accepts:

```rust
// POST /invitations/{token}
pub async fn accept(user: Authenticated<User>, Params(token): Params<String>) -> laravel::Result<Redirect> {
    Invitation::find_by_token_or_fail(&token).await?.accept(&*user).await?;
    Ok(Redirect::to("/dashboard"))
}
```

`accept` checks that the invitation is open and unexpired, that an email invitation is for the user's `email`, that they aren't a member already, and the seats, then adds them with the invitation's role. Joins to one organization take turns under a cache lock, so two people can't both take its last seat and a link accepted twice at once joins once; across servers that needs a shared cache store, such as `database` or `redis`. `decline()` turns down an email invitation, `revoke()` withdraws either kind, and `organization.invitations().filter(Invitation::is_pending())` lists the open ones. Inviting a member, or an address with a pending invitation, is refused.

Sending, accepting and `add_member` check the seats of the organization's [plan](#plans).

### Joining by email domain

An organization may let anyone with a verified address at one of its [verified custom domains](#custom-domains) join, without an invitation:

```rust
acme.auto_join("acme.com").await?;                                    // they may join, as Role::Member
acme.auto_join("acme.com").as_role(Role::Admin).at_signup().await?;   // and join by themselves
acme.stop_auto_join("acme.com").await?;

user.joinable_organizations().await?;      // the organizations their address lets them join
user.join(&acme).await?;                   // Member, with the domain's role
```

The domain has to be verified, or any organization could claim `gmail.com` and collect its users: `auto_join` fails with `DomainNotVerified`, naming the fix, until it is. So does the user's address, which `HasOrganizations::email_verified` reads from the `email_verified_at` column of the framework's `MustVerifyEmail`; override it when verification lives elsewhere. `at_signup` joins a user as soon as their verified address appears, when they sign up verified, as through a social login, or verify it later. Joins take a seat of the plan: past the last one, `join` fails with `SeatLimitReached`, and a sign-up just doesn't join. `MemberJoined` follows each, without an invitation.

## Plans

A plan has seats, counting the owner, and limits of any name. List the plans; an organization's is the one its `plan` setting names, else the first:

```rust
OrganizationServiceProvider::<User>::new().plans([
    Plan::new("free").seats(3).max("projects", 1),
    Plan::new("pro").seats(25).max("projects", 20),
])

acme.settings().set("plan", "pro").await?;
```

The package checks `seats` when a member joins, by invitation, link or `add_member`, and `projects` when a project is created or restored, counting those not trashed. Past a limit, it fails with `PlanLimitReached` (`SeatLimitReached` for seats), a `403` that names the plan and the limit. Check your own limits the same way, as a `Gate` does:

```rust
let plan = acme.plan().await?;
plan.limit("projects");                       // Some(1); None for no limit
plan.allows("projects", 2);                   // false
plan.authorize("invoices", count + 1)?;       // Err(PlanLimitReached) past `max("invoices", ..)`
```

Plans that live elsewhere, such as in your billing tables, come from a `PlanProvider` of your own:

```rust
struct Billing;

#[laravel_organization::async_trait]
impl PlanProvider for Billing {
    async fn plan(&self, organization: &Organization) -> laravel::Result<Plan> {
        Ok(if organization.personal { Plan::new("personal").seats(1) } else { Plan::new("team").seats(10) })
    }
}

OrganizationServiceProvider::<User>::new().plans(Billing)
```

With no plans, every organization is on `Plan::unlimited()`.

## The current organization

`IdentifyOrganization` finds the organization a request is for, checks that the signed-in user is a member, and makes it current. Put it after `Authenticate`:

```rust
route.middleware((Authenticate, IdentifyOrganization)).group(|route| {
    route.get("/dashboard", dashboard);                       // the subdomain, header or session
    route.get("/{organization}/projects/{project}", project); // the path
});
```

It tries each resolver in `ORGANIZATION_RESOLVERS` order, and the first that names an organization decides:

| Resolver | Names the organization by |
| --- | --- |
| `domain` | The host, as one of an organization's [verified custom domains](#custom-domains), such as `app.acme.com` |
| `subdomain` | The host's subdomain of `ORGANIZATION_DOMAIN` (`APP_URL`'s host by default), as the slug in `acme.example.com` |
| `path` | The route's `{organization}` parameter, as the slug |
| `header` | The `X-Organization` header, as the slug, for API clients |
| `session` | What the user last switched to, else their personal organization, else the first they joined |

A name that matches nothing is a `404`, a guest is a `401`, and a user who isn't a member is a `403`. The route's `{project}` or the `X-Project` header names the current project, within the organization.

```rust
user.switch_to(&acme).await?;            // for the session resolver, on `web` routes
Organization::current();                 // the request's organization, or None
Project::current();
pub async fn dashboard(Current(org): Current<Organization>) -> String { org.name } // fails closed
acme.make_current();                     // and Organization::forget_current()
acme.execute(|| async { /* .. */ }).await; // as Acme, then back
```

Views get `organization` and `project`. With the `inertia` feature, so do Inertia pages, as shared props. A job dispatched inside an organization or project runs inside it: they travel in the job's context.

A task spawned with `laravel::task::spawn` shares its context, so it runs in the current organization; one spawned inside `execute` sees `execute`'s organization while `execute` runs, so await it there. `without_organization_scope` doesn't carry into spawned tasks, nor into futures running beside it.

### Custom domains

An organization adds its own domain, publishes the TXT record it gets back at its DNS host, then verifies it. Only a verified domain names the organization in the `domain` resolver:

```rust
let mut domain = acme.domains().add("app.acme.com").await?;
let record = domain.txt_record();
// _laravel-organization.app.acme.com TXT "laravel-organization-verification=4f9c.."

domain.verify().await?;                          // true once the record is there
acme.domains().verify("app.acme.com").await?;    // the same, by name
acme.domains().all().await?;                     // each with `verified()`
acme.domains().remove("app.acme.com").await?;
```

The provider schedules `organization:verify-domains` daily, which checks every domain again: one whose record is gone is unverified, and one whose lookup fails stays as it was. Several organizations may add the same domain, so nobody can squat one and block its owner, but only one may have it verified: verifying a domain another organization holds fails with `DomainTaken` until that one's record is gone. `DomainVerified` and `DomainUnverified` follow each change.

The lookup goes through the `Dns` trait, the system's resolver by default through hickory-resolver. Tests use `FakeDns`, which answers only with what they publish:

```rust
let dns = FakeDns::default();
OrganizationServiceProvider::<User>::new().dns(dns.clone());

dns.publish(domain.txt_record());
assert!(domain.verify().await?);
```

Pass 1's `organizations.domain` column is gone: its values became domains to verify, since nothing had checked them.

## Scoped models

Mark a model whose rows belong to an organization with `#[belongs_to_organization]`, or to a project with `#[belongs_to_project]`, above `#[model]`. It needs a `pub organization_id: i64` (or `project_id`) column:

```rust
use laravel::model::{create, model};
use laravel_organization::prelude::*;

#[belongs_to_organization]
#[model]
pub struct Invoice {
    pub id: i64,
    pub organization_id: i64,
    pub number: String,
    #[default]
    pub paid: bool,
}

let invoices = Invoice::scoped().filter(Invoice::number.starts_with("2026")).get().await?;
let invoice = Invoice::scoped().find_or_fail(id).await?;
create!(Invoice { number: "1001" }).await?; // in the current organization
update!(Invoice::scoped() { paid: true }).await?;
```

- **Reads, updates and deletes** start from `Invoice::scoped()`, which keeps the current organization's rows. For a relation or an eager load, filter with `Invoice::tenant_scope()`: `user.invoices().filter(Invoice::tenant_scope())`, or `User::invoices.query(|q| q.filter(Invoice::tenant_scope()))`.
- **Creates** fill in the current organization. A create that names another one fails with `CrossTenantWrite`; outside any organization, as in a seeder, a create names its own.
- **Inserts** that run no hooks, `Invoice::insert(rows)` and `db::table("invoices").insert(..)`, fail with `UnscopedInsert` inside an organization, since nothing could fill in or check their `organization_id`. Create many rows with `create!([Invoice { .. }, Invoice { .. }])`, which fills it in, or insert inside `without_organization_scope(..)`, naming each row's. Outside any organization, as in a seeder, an insert names its own.
- **A model's own writes**, `update!(invoice { .. })` and `invoice.delete()`, check that the row is the current organization's.
- **No current organization fails closed**: `Invoice::scoped()` and creates fail with `NoCurrentOrganization` instead of reading or writing every row.
- **Crossing organizations is explicit**: `Invoice::without_organization_scope()` reads every organization's rows, and `without_organization_scope(async { .. })` lets the code inside read and write across them.
- **Route binding**: take `Scoped(invoice): Scoped<Invoice>` rather than `invoice: Invoice`, which finds the row by key within the organization, so another organization's key is a `404`.
- **Project models** do the same with the current project, and `Task::without_project_scope()` reads every project's rows in the current organization.

A model with hooks of its own, `#[model(hooks)]`, calls `laravel_organization::hooks::{creating, updating, deleting}` from them.

### Validation

The framework's `unique` and `exists` rules take the model's `tenant_scope()` as their filter, so an invoice number has to be unique in its organization only, and a customer has to be one of the organization's:

```rust
#[laravel::input]
#[validate(authenticated)]
pub struct StoreInvoice {
    #[validate(required, unique(Invoice::number, filter = Invoice::tenant_scope()))]
    number: String,
    #[validate(required, exists(Customer::id, filter = Customer::tenant_scope()))]
    customer_id: i64,
}
```

In a `rules` function, `Rule::unique_in_organization` and `Rule::exists_in_organization` from `OrganizationRules`, in the prelude, are the same rules: the framework's `Unique` and `Exists` builders, filtered. An edit form keeps its row's own value with `ignore`:

```rust
impl ValidatesRequest for UpdateInvoice {
    async fn authorize(request: &Request) -> laravel::Result<bool> {
        request.authenticated().await
    }

    // PUT /invoices/{invoice}
    async fn rules(&self, request: &Request, rules: Rules) -> laravel::Result<Rules> {
        let invoice = request.route("invoice").and_then(|id| id.parse::<i64>().ok());
        Ok(rules
            .field("number", [Rule::unique_in_organization(Invoice::number).ignore(invoice)])
            .field("customer_id", [Rule::exists_in_organization(Customer::id)]))
    }
}
```

The rules read the current project's rows for a project model. With no tenant current they fail with `NoCurrentOrganization`, and a `unique` or `exists` without the filter fails with `UnscopedQuery`, as any unscoped query of the table does. `ignore = route("invoice")` finds the row by plain route binding, which the guard refuses for a scoped model, so ignore the row by its key as above.

### How the scope is enforced

Laravel Rust's `#[model]` generates `Invoice::all()`, `find()`, `query()`, route binding and the queue's model reloads, and gives a package no hook into the queries they start: there are hooks for single-model writes, and none for reads. So the scope can't be added to `Invoice::all()`. Instead:

1. **A typed API**: `scoped()`, `tenant_scope()`, `Scoped<M>`, and hooks that fill in and check the tenant on every model write.
2. **A guard** that makes forgetting the scope an error. The provider registers a `before_executing` callback on every connection, and `#[belongs_to_organization]` registers the model's table. Before a select, update or delete of a scoped table runs, the guard checks that its condition compares the tenant column. One that doesn't fails with `UnscopedQuery`, naming the model and the fix, so `Invoice::all()`, `Invoice::find(id)`, `taylor.invoices().get()`, a bulk `update!` and plain route binding fail rather than return or change another organization's rows. A model's own update or delete names only its key, so the guard lets it through only right after the model's hooks checked its tenant. An update that sets the tenant column is refused. With no current organization, `scoped()` compares the column with `NULL`, which matches no row, and the guard turns that into `NoCurrentOrganization`.

The guard reads each driver's SQL alike, and SQL written by hand: it ignores case, quoting and spacing. On MySQL, which has no `returning`, `create!` reads the new row back by its key, which the guard allows right after the model's `creating` hook. An insert of a scoped table passes right after the model's `creating` hook filled in and checked its tenant, as `create!`'s does; one that ran no hook is refused inside a tenant with `UnscopedInsert`. An upsert of a scoped table, which would overwrite whichever row it conflicts with, is refused outside `without_organization_scope`. CI runs the suite on SQLite, PostgreSQL 16 and MySQL 8.4.

The limits, which `tests/scoping.rs` and `tests/limits.rs` pin down:

- The guard reads the SQL, not the bound values: a hand-written `filter(Invoice::organization_id.eq(other))` is an explicit choice it lets through, as is `without_organization_scope`.
- `invoice.refresh()`, `fresh()` and `update_values()` read by key alone, like `find`, so they fail on a scoped model: read it again with `Invoice::scoped().find(id)`.
- A queued job that carries a scoped model fails, because the worker reloads it by key alone. Carry its key and read it with `scoped()`, which works: the job runs in its organization.
- `insert` runs no hooks, and the guard sees its placeholders, not the values they bind, so it can't fill in or check the tenant: inside a tenant, it's refused rather than trusted.
- Raw `db::query!` and `db::table` reads, updates and deletes of a scoped table must compare its tenant column too, unqualified or qualified with the table's name; a column qualified with an alias, as `i.organization_id`, isn't recognized, and the query fails closed.
- The `unique` and `exists` validation rules need the tenant scope as their filter, or `Rule::unique_in_organization`, and a `unique` rule's `ignore = route(..)` binds the row unscoped and fails: see [validation](#validation).

**The upstream hook that would make it automatic**: in `laravel-rust-database`, have `model::__query::<M>()`, which every model query starts from (`query()`, `all()`, `find()`, relations, route binding, the queue's reload), apply a scope trait that `#[model]` implements as a no-op, the way it implements `Hooks`: `trait Scopes { fn scope(query: Builder<Self>) -> Builder<Self> { query } }`, opted into with `#[model(scopes)]`, with `Builder::without_scopes()` to opt out. For inserts, a `Hooks::inserting(rows: &mut [Values])` that `Model::insert` and `upsert` call would let the package fill in the tenant there too. `#[belongs_to_organization]` would implement it, `Invoice::all()` would be scoped like Eloquent's global scopes, and the guard could stay as a check rather than the enforcement.

### Row-level security

On PostgreSQL, the database can keep the organizations apart too, behind the guard. Turn it on for a scoped model's table in a migration, and for requests in `src/app.rs`:

```rust
// database/migrations/2026_12_12_000000_secure_invoices.rs
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    laravel_organization::rls::enable(tx, "invoices").await
}

// src/app.rs
providers.add(OrganizationServiceProvider::<User>::new().row_level_security());
```

`rls::enable` enables and forces row-level security on the table, with a policy that keeps the rows of the organization the setting `laravel_organization.organization_id` names: a project model's are its organization's projects'. With `row_level_security()`, `IdentifyOrganization` runs each request in a transaction whose first statement sets it with `set_config(.., true)`, the same as `SET LOCAL`, so even a query with the guard off, inside `without_organization_scope`, gets only the request's organization's rows, and a write of another's is refused. `rls::disable` turns it off again. Both do nothing on MySQL and SQLite, so one migration serves every database.

The limits:

- The policy lets every row through when no organization is set, so commands, jobs, migrations and the purge work as before: it guards requests, and the guard stays the first line everywhere.
- A request holds its connection until it's done, a task it spawns with `laravel::task::spawn` can't query, as in any transaction, and a statement that fails ends the transaction for the rest of the request.
- Forcing the policy applies it to the table's owner, usually the application's role, but superusers and roles with `BYPASSRLS` still see every row.
- Leave it off `organization_domains`: verifying a domain checks every organization's.

**The upstream hook that would make it per query**: the framework runs SQL on a pooled connection only when it opens one (`init_sql`), and `before_executing` is synchronous, so a package can't set the tenant on the connection a query checks out; a transaction is the one place it can pin one. In `laravel-rust-database`, a checkout hook, `db::manager().on_checkout(|connection| async { .. })` with a matching `on_checkin`, or session variables the pool applies from the context, as `Connection::session_settings(|| vec![("laravel_organization.organization_id", id)])` with `SET` on checkout and `RESET` on return, would let each query run with its tenant, without a transaction around the request.

## Beyond the database

The cache, files, broadcast channels and logs take the organization too.

```rust
// The cache: keys under `organization:{id}:`, in the default store or another
acme.cache().put("stats", &stats, 10.minutes()).await?;
let stats: Option<Stats> = laravel_organization::cache()?.get("stats").await?;   // the current organization's
acme.cache().store("redis").remember("report", 1.hour(), async || build().await).await?;

// Files: paths under `organizations/{id}/`, on the default disk or another
acme.storage().put("invoices/1001.pdf", pdf).await?;
let pdf = laravel_organization::storage()?.get("invoices/1001.pdf").await?;      // the current organization's
acme.storage().disk("s3").files("invoices").await?;                              // ["invoices/1001.pdf"]
```

`cache()` and `storage()` fail with `NoCurrentOrganization` outside an organization. Paths go in and come out relative to the organization, and can't leave its directory, since the disk refuses `..`. Neither wraps every method of the framework's: `acme.cache().key("stats")` and `acme.storage().path("logo.png")` give the key and path for the rest. A purge leaves files and cache entries; delete the files in an `OrganizationPurged` listener with `event.organization.storage().delete_directory("")`, and let the entries expire.

Broadcast channels are under `organizations.{slug}`, and `channel.organizations()` in `routes/channels.rs` lets the organization's members, and only them, subscribe to `organizations.{slug}` and `organizations.{slug}.{name}`; a trashed or suspended organization's channels refuse everyone:

```rust
// routes/channels.rs
pub fn routes(channel: &mut Channels) {
    channel.organizations();
}

// An event with the organization: a model formats as its route key, the slug
#[derive(Event)]
#[event(broadcast(private = "organizations.{organization}.invoices"))]
pub struct InvoicePaid {
    pub organization: Organization,
    pub number: String,
}

acme.channel("invoices")?;                                              // for `Broadcast::broadcast_on`
acme.broadcast("exports").send("export.progress", json!({ "percent": 75 })).await?;
```

While an organization is current, every log line carries `organization_id`, and `project_id` with a project, through `laravel::context`, so jobs dispatched there carry them too. The request's work, and `execute`'s, run in an `organization` span with both, so traces show them.

## A database for each organization

`DatabasePerOrganization` gives each organization a database of its own, on the default connection's server, for the tables of your scoped models:

```rust
// src/app.rs
laravel::db::migrations!(fn tenant_migrations = "database/tenant");

providers.add(OrganizationServiceProvider::<User>::new().isolation(
    DatabasePerOrganization::new().migrations(tenant_migrations()),
));
```

Each organization's database, `{database}_{id}` beside the default connection's, or a SQLite file beside its file, is created and migrated with `database/tenant` when the organization is created, and dropped when it's purged. `laravel organization:migrate [--organization acme]` creates any that are missing and runs their pending migrations, as after a deploy that adds one. `.database(|organization| ..)` names them yourself.

Requests behind `IdentifyOrganization`, and `execute`, run with the organization's database as their default connection, registered at runtime as `organization_{id}`, so `create!(Invoice { .. })` and `Invoice::scoped()` go there. The central database keeps the users, the package's tables (organizations, projects, memberships, invitations, domains, the audit log) and the framework's. The package's own queries go to it whatever the default; your code reaches it from inside an organization with `central`:

```rust
pub async fn show(Current(organization): Current<Organization>) -> laravel::Result<Json<Value>> {
    let notes = Note::scoped().get().await?;                        // Acme's database
    let owner = central(|| User::find_or_fail(organization.owner_id)).await?; // the central one
    // ..
}
```

The guard is off, since each database has one organization's rows; scoped models still fill in and check their tenant column. The tables in `database/tenant` can't have foreign keys to central tables, as `organizations`, since they're in another database. Point the database cache, queue and session stores at the central connection by name, as `DatabaseStore::new().connection("postgres")`, or an organization's request uses its database for them.

The default connection needs a URL, as `DATABASE_URL` gives it, to make the others from: the application doesn't start otherwise.

## Policies

`OrganizationPolicy` and `ProjectPolicy` check abilities by the default roles: members may `view`, admins may `update`, `invite`, `manage_members` and `create_project`, admins and the owner may `impersonate` a member below them, and the owner may `delete` and `transfer_ownership`. In a project, the role is the project's:

```rust
user.authorize(OrganizationPolicy::invite, &acme).await?;
let may_edit = user.can(ProjectPolicy::update, &website).await?;
```

With roles of your own, write the policy with `has_role_in`:

```rust
#[policy]
impl InvoicePolicy {
    pub async fn update(user: &User, invoice: &Invoice) -> laravel::Result<bool> {
        let organization = Organization::find_or_fail(invoice.organization_id).await?;
        user.has_role_in(&organization, Role::Admin).await
    }
}
```

## Impersonation and the audit log

An admin may sign in as a member to see what they see, then go back. `Impersonate`, in the prelude, adds it to the framework's `Auth`, on `web` routes:

```rust
// POST /members/{member}/impersonate, behind IdentifyOrganization
pub async fn impersonate(
    auth: Auth<User>,
    Current(organization): Current<Organization>,
    Params(member): Params<i64>,
) -> laravel::Result<Redirect> {
    let member = User::find_or_fail(member).await?;
    auth.impersonate(&organization, &member).await?;
    Ok(Redirect::to("/dashboard"))
}

// routes/web.rs: the banner's form posts here, and it signs the admin back in
route.post("/impersonation/leave", leave_impersonation::<User>);
```

`impersonate` checks `OrganizationPolicy::impersonate` itself, so a route can't forget to: an admin, or the owner, may impersonate a member whose role is below theirs, never the owner, themselves, or someone outside the organization. The organization becomes the session's. One impersonation at a time: starting another fails with `AlreadyImpersonating`.

While it lasts, views get `impersonation`, and Inertia pages too with the `inertia` feature, and `laravel_organization::impersonation()` returns it: who the admin is, whom they're signed in as, and where. Put the banner in your layout, or your own at `resources/views/vendor/organization/impersonation.html`:

```html
{% include "organization::impersonation" %}
```

The `organization_audit` table keeps the organization's sensitive actions: `impersonation.started` and `impersonation.stopped`, `role.changed`, `ownership.transferred` and `member.removed`, each with the actor, the target, the time and the IP. The actor is the user `IdentifyOrganization` signed in, or the impersonator for an impersonation, and an action taken while impersonating names the admin in `details.impersonated_by`:

```rust
for entry in acme.audit().order_by(Audit::id).get().await? {
    println!("{} by {:?} on {:?} from {:?} at {}", entry.action, entry.actor_id, entry.target_id, entry.ip, entry.created_at);
}
```

The audit log is in the central database, beside the organizations, and the export and the purge take its rows.

## Events

| Event | When |
| --- | --- |
| `OrganizationCreated`, `ProjectCreated` | After every create of the model |
| `OrganizationTrashed`, `OrganizationRestored`, `ProjectTrashed`, `ProjectRestored` | `trash()` and `restore()` |
| `MemberInvited` | An email invitation is sent or a link created |
| `InvitationDeclined`, `InvitationRevoked` | `decline()` and `revoke()` |
| `MemberJoined` | `accept()` or `add_member()` in an organization, with the invitation if any |
| `MemberRemoved` | `remove_member()` in an organization |
| `RoleChanged` | A role changes in an organization, or a project's override is set or cleared |
| `OwnershipTransferred` | `transfer_ownership()` |
| `OrganizationSwitched` | `switch_to()` |
| `OrganizationSuspended`, `OrganizationUnsuspended` | `suspend()` and `unsuspend()` |
| `OrganizationPurged` | `purge()`, by hand or by `organization:purge` |
| `OrganizationExported` | `export()`, with the `disk` and `path` it was written to |
| `ImpersonationStarted`, `ImpersonationStopped` | `auth.impersonate()` and `auth.leave_impersonation()` |
| `DomainVerified`, `DomainUnverified` | A custom domain's TXT record is found, or is gone |

`OrganizationCreated` and `ProjectCreated` follow `laravel::model::Created<..>`, so `event::fake()` records that instead; fake them with `event::fake().only::<OrganizationCreated>()`.

## Commands

```shell
laravel organization:create "Acme" --owner dana@example.com [--slug acme] [--personal]
laravel organization:list [--trashed]
laravel organization:purge             # scheduled daily: purges those trashed past ORGANIZATION_PURGE_AFTER_DAYS
laravel organization:verify-domains    # scheduled daily: checks every custom domain's TXT record again
laravel organization:migrate [--organization acme]   # each organization's own database, with DatabasePerOrganization
```

## Configuration

| Variable | Default | |
| --- | --- | --- |
| `ORGANIZATION_RESOLVERS` | `domain,subdomain,path,header,session` | The resolvers, in order |
| `ORGANIZATION_HEADER` | `X-Organization` | The header that names the organization |
| `ORGANIZATION_PROJECT_HEADER` | `X-Project` | The header that names the project |
| `ORGANIZATION_DOMAIN` | `APP_URL`'s host | The domain whose subdomains are slugs |
| `ORGANIZATION_PROJECTS` | `true` | Give organizations projects; `false` for organizations only |
| `ORGANIZATION_PERSONAL` | `false` | Give every new user a personal organization, named "Dana's Organization" |
| `ORGANIZATION_INVITATION_LIFETIME` | `10080` (minutes) | How long an invitation lasts |
| `ORGANIZATION_INVITATION_URL` | `/invitations/{token}` | The page that accepts an invitation |
| `ORGANIZATION_PURGE_AFTER_DAYS` | `30` | How long a trashed organization waits for `organization:purge` |

They're the `OrganizationConfig` section, which `with_config` can change, as `config.section_mut::<OrganizationConfig>().resolvers = vec![Resolver::Header]`.

## Testing

Run code as an organization with `execute`, and requests with the header:

```rust
let invoices = acme.execute(|| Invoice::scoped().get()).await?;

app.get("/invoices").header("x-organization", "acme").acting_as(&user).await.assert_ok();
```

`execute` takes a closure so the queries inside it are built once the organization is current. The package's own tests run with `cargo test` on SQLite in memory; `cargo test --all-features` adds the Inertia props.

## Trying it out

`examples/organization-demo` is a small JSON app: sign up with a personal organization, create an organization and a project, within a free plan of three members and one project, make an invitation link, accept it as a second user, switch organizations, and write and list notes, a scoped model whose text is unique in its organization. `tests/demo.rs` walks through it, and CI builds it.

```shell
cargo run --example organization-demo -- key:generate
cargo run --example organization-demo -- migrate
cargo run --example organization-demo -- serve
```

Then, from another terminal:

```shell
json='Content-Type: application/json'
curl -c taylor -H "$json" -d '{"name":"Taylor","email":"taylor@example.com","password":"password1"}' localhost:8000/signup
curl -b taylor -H "$json" -d '{"body":"Hello"}' localhost:8000/notes      # in Taylor's personal organization
curl -b taylor -c taylor -H "$json" -d '{"name":"Acme"}' localhost:8000/organizations
curl -b taylor -c taylor -X POST localhost:8000/organizations/acme/switch
curl -b taylor localhost:8000/notes                                       # []: Acme has none
curl -b taylor -X POST localhost:8000/invite-links                        # a link for a second user
```

`key:generate` writes the key to `.env`, and the data goes to `organization-demo.sqlite`, both beside where you run it.

## Limits and upstream hooks

What a package can't do on Laravel Rust 0.3.0, and the hook that would let it:

- **Scoping every model query**: `#[model]` gives a package no hook into the queries it starts, so the guard fails an unscoped one rather than scoping it. Hook: a `Scopes` trait applied in `model::__query::<M>()`, [above](#how-the-scope-is-enforced).
- **Filling in an insert's tenant**: `Model::insert` and `upsert` run no hook, so the guard refuses them inside a tenant. Hook: `Hooks::inserting(rows: &mut [Values])`.
- **Row-level security per query**: no hook runs SQL when a pooled connection is checked out, so the tenant is set for a whole request, in a transaction. Hook: `db::manager().on_checkout(..)`, or session settings the pool applies, [above](#row-level-security).
- **Keeping a model on the central database**: `#[model(connection = "..")]` is a constant, and `using_connection` moves every model, so with a database for each organization, code in an organization's request reaches the central tables with `central(|| ..)`. Hook: a connection resolver that `__query` consults, `db::manager().route(|model: &ModelMeta| Option<String>)`, [below](#a-database-for-each-organization).
- **A custom storage disk**: the framework has no custom-disk hook, so `storage()` prefixes paths on the existing disks.

## License

MIT
