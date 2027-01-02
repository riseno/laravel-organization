# laravel-organization

Organizations, members and multi-tenancy for [Laravel Rust](https://laravel.com/rust), with models that can't leak another tenant's rows.

## Why

Every SaaS needs the same account layer: organizations with projects, members with roles, invitations, and a current tenant that every query respects. This package is that layer, as Laravel-style models, middleware and policies. Tenants share one database by default, and a query of a scoped model that forgets the scope fails instead of returning another organization's rows. Or each organization has [a database of its own](#a-database-for-each-organization), and a query of its tables on another database fails the same way.

## Installation

Requires Rust 1.99 or newer and `laravel-rust` 0.7.0, on SQLite, PostgreSQL or MySQL. laravel-organization 0.5.x is for `laravel-rust` 0.5, 0.4.x for 0.4, and 0.2.x for 0.3.

```toml
[dependencies]
laravel-organization = "0.6"
```

Then register the provider and run `migrate`: see [Setup](#setup).

## At a glance

```rust
// Setup: src/app.rs and src/models/user.rs
providers.add(OrganizationServiceProvider::<User>::new());
impl HasOrganizations for User {}

// Organizations and members
let acme = create!(Organization { name: "Acme", owner_id: user.user_id() }).await?;  // slug "acme"
let website = create!(acme.projects() { name: "Website" }).await?;
acme.add_member(&dana, Role::Member).await?;
website.add_member(&dana, Role::Admin).await?;          // Dana's role in Website only
dana.has_role_in(&website, Role::Admin).await?;         // true: that role or higher
dana.has_permission_in(&website, "tasks:create").await?; // by her role's permissions there

// Invitations
acme.invite("dana@example.com").as_role(Role::Admin).send().await?;
let link = acme.invite_link().expires_in(7.days()).create().await?;   // link.url()
let code = acme.invite_code().expires_in(7.days()).create().await?;   // "PARK-4821", typed to join
Invitation::find_by_token_or_fail(&token).await?.accept(&dana).await?;

// The current organization
route.middleware((Authenticate, IdentifyOrganization)).group(|route| { /* .. */ });
route.get("/billing", billing).middleware(RequirePermission("billing:view")); // in it: 403 without
pub async fn dashboard(Current(organization): Current<Organization>) { /* .. */ }
user.switch_to(&acme).await?;                           // kept in the session
acme.execute(|| Invoice::scoped().get()).await?;        // in a command or test
fn middleware(&self) -> InOrganization { InOrganization } // a job, in its organization

// Scoped models
#[belongs_to_organization]
#[model]
pub struct Invoice { pub id: i64, pub organization_id: i64, pub number: String }

Invoice::scoped().get().await?;                         // the current organization's invoices
create!(Invoice { number: "1001" }).await?;             // organization_id filled in
pub async fn show(Scoped(invoice): Scoped<Invoice>) { /* .. */ }  // bound within the organization
Invoice::all().await?;                                  // Err(UnscopedQuery): the scope is missing
Invoice::without_organization_scope().get().await?;    // every organization's, on purpose

// A database for each organization, which `laravel organization:migrate` keeps up to date
providers.add(OrganizationServiceProvider::<User>::new().isolation(
    DatabasePerOrganization::new().migrations(tenant_migrations()).seeder(tenant),
).members::<Member>());                                         // members in its database sign in to it
route.middleware(IdentifyOrganization::guests()).group(|route| { // login, SSO: no user yet
    route.post("/login", login);                                  // auth.attempt(..), auth: MemberAuth<Member>
    route.get("/", home).middleware(AuthenticateMember);          // a guest goes to its own /login
});
Authenticate::via::<MemberGuard<Member>>();                     // the guard alone, as for an admin panel
#[in_organization_database]
#[model]
pub struct Category { pub id: i64, pub name: String }   // in each organization's database alone

// Its data
let sealed = acme.encrypter().await?.encrypt_string("..")?; // its own key, destroyed at its purge
let zip = acme.export().with_files().await?;                // rows and files; zip.temporary_url(..)
```

[`docs/api.md`](docs/api.md) lists every public type, method, event and error.

## Contents

- **Start:** [Setup](#setup) · [Organizations and projects](#organizations-and-projects) · [Members and roles](#members-and-roles) · [Permissions](#permissions) · [Invitations](#invitations)
- **Tenancy:** [The current organization](#the-current-organization) · [Scoped models](#scoped-models) · [Row-level security](#row-level-security) · [A database for each organization](#a-database-for-each-organization)
- **A database for each organization:** [Setup](#a-database-for-each-organization) · [Migrations and seeding](#migrations-and-seeding) · [Tables only in each organization's database](#tables-only-in-each-organizations-database) · [The central database](#the-central-database) · [Queued jobs](#queued-jobs) · [Members](#members-in-each-organizations-database) and [routes before sign-in](#routes-before-sign-in) · [Pools and connections](#pools-and-connections) · [Testing](#testing-with-a-database-for-each-organization)
- **Running a SaaS:** [Plans](#plans) · [Settings and feature flags](#settings-and-feature-flags) · [Lifecycle](#lifecycle) · [Custom domains](#custom-domains) · [Beyond the database](#beyond-the-database) · [Impersonation and the audit log](#impersonation-and-the-audit-log)
- **Reference:** [Policies](#policies) · [Events](#events) · [Commands](#commands) · [Configuration](#configuration) · [Testing](#testing) · [Limits](#limits)

## Setup

Register the provider with your user model, then migrate.

```rust
// src/app.rs
use laravel_organization::OrganizationServiceProvider;

.with_providers(|providers| {
    providers.add(OrganizationServiceProvider::<User>::new());
})
```

```rust
// src/models/user.rs
impl laravel_organization::HasOrganizations for User {}
```

```shell
laravel migrate
```

- The provider adds the package's tables (`organizations`, `projects`, `project_plan_slots`, `memberships`, `invitations`, `organization_domains`, `organization_audit`, `organization_keys`), the `organization:*` commands, its views (the invitation email and the impersonation banner), and the guard that fails unscoped queries.
- `User`'s key may be the `u64` that `laravel new` generates, or an `i64`. The package keeps user keys as `i64`, so `user.user_id()` is the one to compare with a `Member`'s `user_id` or to give an organization's `owner_id`.
- The package's migrations are named `0001_01_02_*`, so they run after the framework's `0001_01_01_*` ones and before the application's own, whatever their dates: a migration of yours can reference `organizations` or `projects` in a foreign key.
- `use laravel_organization::prelude::*;` brings the traits and types into scope.
- The default `database` feature is the whole package, through the application's driver, such as `laravel-rust`'s `database-postgres`. The `inertia` feature shares the current organization and project with Inertia pages.
- The provider's builder turns on the rest, each in its section: [`roles`](#members-and-roles), [`permissions`](#permissions), [`plans`](#plans), [`isolation`](#a-database-for-each-organization), [`members`](#members-in-each-organizations-database), [`row_level_security`](#row-level-security), [`dns`](#custom-domains) and [`invitation_code_limits`](#invitations).

## Organizations and projects

`Organization` and `Project` are `#[model]`s, so `create!`, `update!`, queries and route model binding work as for your own models.

```rust
use laravel::model::create;
use laravel_organization::prelude::*;

let acme = create!(Organization { name: "Acme", owner_id: user.user_id() }).await?;
let website = create!(acme.projects() { name: "Website" }).await?;

assert_eq!((acme.slug.as_str(), website.slug.as_str()), ("acme", "website"));
assert_eq!(website.owner_id, user.user_id()); // the organization's owner unless the create names one
```

- Each has a name, a slug made from the name, an owner, `settings` (a JSON object), soft deletes and timestamps.
- A slug is unique: among organizations for an organization, within its organization for a project. A taken one gets `-2`, `-3` and so on. Two servers creating one name at once may both pick the same free one: the database keeps it unique, so the later insert fails with its unique violation, which a request answers as the form's `unique` rule would, "The slug has already been taken.", and trying the create again gets the next slug.
- A slug is lowercase letters, digits and dashes, since it goes in URLs, subdomains, headers and file names. One made from the name is transliterated to ASCII first, as Laravel's `Str::slug` does, so "Café Noir" is `cafe-noir`, "Großbäckerei Müller" `grossbackerei-muller` and "北京烤鸭" `bei-jing-kao-ya`, and is `organization` when nothing is left. One you give, at a create or a rename, fails with `InvalidSlug` unless it's those already; a form checks it first with `#[validate(required, OrganizationSlug, unique(Organization::slug))]`.
- Route model binding finds both by slug, as in `/{organization}/projects/{project}`.
- `Project::scoped()` reads the current organization's projects that aren't trashed, as Laravel's soft deletes do; `Project::with_trashed()` reads them all, and `Project::only_trashed()` the trashed ones.
- Trashing, suspending, purging and exporting are under [Lifecycle](#lifecycle).

**Organizations only.** Set `ORGANIZATION_PROJECTS=false`: the `projects` table isn't created, requests don't name a project, and creating one fails with `ProjectsTurnedOff`.

**A level of your own.** A level below projects, such as environments, is a model with the tenant columns that belongs to the project and implements `Tenant`:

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

The owner is `owner_id`; everyone else is a member with a role, which projects inherit unless a project overrides it.

```rust
acme.add_member(&dana, Role::Member).await?;
website.add_member(&dana, Role::Admin).await?; // an override, in this project only

dana.role_in(&acme).await?;                    // Some(Role::Member)
dana.role_in(&website).await?;                 // Some(Role::Admin)
dana.has_role_in(&docs, Role::Admin).await?;   // false: the Docs project inherits Member

acme.update_role(&dana, Role::Admin).await?;
website.remove_member(&dana).await?;           // the override goes: the organization's role again
acme.remove_member(&dana).await?;              // out of Acme and its projects
```

- `has_role_in` asks for a role or a higher one, by the order of the roles.
- `acme.members()` lists everyone with their role there, the owner first, and whether the role is inherited. `acme.members().with_users::<User>()` gives each with their user, as Jetstream's `$team->users` does: `member.user.name`, `member.role`.
- `user.organizations()` lists what the user owns or belongs to; `user.is_member_of(&acme)` and `user.owns(&acme)` answer the obvious.
- The owner can't be removed, demoted or overridden. `acme.transfer_ownership(&dana)` makes a member the owner, and the previous owner becomes the highest role below owner. A transfer from a copy whose owner changed meanwhile, as another transfer went first, fails with `OwnershipChanged`, a `409`, and changes nothing.
- A project role needs the user in the organization first.
- Deleting a user trashes the organizations they own, their personal one too, as Jetstream's `DeleteUser` deletes their teams, with an `OrganizationTrashed` each, and removes their memberships of the others, all at once: a failure leaves neither half. A trashed one keeps its members and can be restored until it's [purged](#lifecycle). It takes `user.delete()` or `User::destroy(..)`: a query delete, as `User::query().filter(..).delete()`, runs no model events, so it leaves the organizations as they are.

**Roles of your own.** The roles are `Role::Owner`, `Role::Admin` and `Role::Member` by default. List your own, highest first:

```rust
const BILLING: Role = Role::custom("billing");

OrganizationServiceProvider::<User>::new().roles([Role::Owner, Role::Admin, BILLING, Role::Member])
```

An enum of your own works too, through `From<YourRole> for Role`. A role that isn't listed is refused with `UnknownRole`, and so is a list without `Role::Owner`, when the application starts. What each role may do is under [Permissions](#permissions).

**Taking a role out.** Memberships, pending invitations and custom domains keep a role's name, so move their rows to another role first, in a migration:

```sql
UPDATE memberships SET role = 'member' WHERE role = 'billing';
UPDATE invitations SET role = 'member' WHERE role = 'billing';
UPDATE organization_domains SET auto_join_role = 'member' WHERE auto_join_role = 'billing';
```

A membership left with it still lists its member, with a role below every listed one and no permissions, and the first such row logs a warning; `acme.update_role(&dana, Role::Member)` moves them. An invitation or a domain left with it fails with `UnknownRole` when it would make someone a member.

**A role in a form.** `Role` is a form field: it takes a configured role's name, never `owner`, which only `transfer_ownership` gives, and any other value fails the field with Laravel's "The selected role is invalid.":

```rust
#[laravel::input]
#[validate(authenticated)]
pub struct InviteMember {
    #[validate(required, email)]
    email: String,
    #[validate(required)]
    role: Role,
}
```

To list the roles in that message, give the field its own: `#[validate(required, invalid = "The role must be one of: admin, member.")]`.

## Permissions

Each role may do what its permissions say, as Jetstream's roles do. List them beside the roles; the owner has every one:

```rust
OrganizationServiceProvider::<User>::new()
    .roles([Role::Owner, Role::Admin, BILLING, Role::Member])
    .permissions(Role::Admin, ["*"])
    .permissions(BILLING, ["invoices:*", "plan:update"])
    .permissions(Role::Member, ["invoices:view", "tasks:create"])

dana.has_permission_in(&acme, "invoices:update").await?;   // by Dana's role in Acme
dana.has_permission_in(&website, "tasks:create").await?;   // by her role in Website: its override, else Acme's
dana.permissions_in(&website).await?;                      // ["invoices:view", "tasks:create"]
```

- A permission is parts separated by `:`, as `invoices:update`. A `*` part stands for any one part, and a last `*` for all the rest: `invoices:*` covers `invoices:update` and `invoices:lines:delete`, `*:create` each `..:create`, as in Jetstream, and `*` every permission.
- A list says what a role may do, never what it may not: there are no exclusions, as in Jetstream, so "everything but billing" is a list of the rest, as `["invoices:*", "projects:*", "members:*"]`.
- The owner has every permission, so `permissions_in` gives them `["*"]`, and someone who isn't a member has none. A role has the permissions listed for it, not those of the roles below it.
- Without `.permissions(..)`, only the owner has any. A list for a role that `.roles` doesn't have, for `Role::Owner`, or with an empty part, as `invoices:`, stops the application from booting.

**In a policy**, ask for the permission rather than a role:

```rust
#[policy]
impl TaskPolicy {
    pub async fn create(user: &User, project: &Project) -> laravel::Result<bool> {
        user.has_permission_in(project, "tasks:create").await
    }
}
```

**On a route**, `RequireRole` and `RequirePermission`, as spatie's `role:` and `permission:` middleware, go after `IdentifyOrganization` and ask about the current project when the request names one, else the organization:

```rust
route.middleware((Authenticate, IdentifyOrganization)).group(|route| {
    route.get("/settings", settings).middleware(RequireRole(Role::Admin));   // admin or higher
    route.put("/invoices/{invoice}", update).middleware(RequirePermission("invoices:update"));
});
```

- A member without it gets a `403` that names what's missing and who can help, `MissingRole` or `MissingPermission`: "This page needs the invoices:update permission in this organization, which your role doesn't have. Ask its owner or an admin for a role that has it." A permission only the owner has, as no role's list covers it, says "which only its owner has. Ask its owner."
- Without `IdentifyOrganization` before them, nothing is current to ask about, and they fail with `NoCurrentOrganization`.

## Invitations

An email invitation is for one address and used once; a link is for whoever holds it, until it expires or is revoked; a code, as `PARK-4821`, is for whoever types it, once.

```rust
acme.invite("dana@example.com").as_role(Role::Admin).invited_by(&user).send().await?;
let link = acme.invite_link().as_role(Role::Member).expires_in(7.days()).create().await?;
let url = link.url();
let code = acme.invite_code().metadata(json!({ "person_id": 7 })).expires_in(7.days()).create().await?;
let typed = &code.plain_text_token;   // "PARK-4821": show it, or print it on a letter
```

The link opens a page, so route a `GET` that shows the invitation, open to guests, beside the `POST` that accepts it:

```rust
// GET /invitations/{token}, outside Authenticate: what the link invites to
pub async fn show(Params(token): Params<String>) -> laravel::Result<View> {
    let invitation = Invitation::find_by_token_or_fail(&token).await?;
    let organization = Organization::find_or_fail(invitation.organization_id).await?;
    Ok(view("invitations.show", data! { organization => organization.name, role => invitation.role, token }))
}

// POST /invitations/{token}, behind Authenticate: the page's form posts here
pub async fn accept(user: Authenticated<User>, Params(token): Params<String>) -> laravel::Result<Redirect> {
    Invitation::find_by_token_or_fail(&token).await?.accept(&*user).await?;
    Ok(Redirect::to("/dashboard"))
}
```

A guest signs up, or logs in, from the page and comes back to accept, with the address an email invitation was sent to. `POST /invitations/{token}/decline` with `decline()` is the page's other button.

- **Tokens:** the database keeps only a SHA-256 of each one. `send()` and `create()` return a `NewInvitation`, which, like Sanctum's `NewAccessToken`, holds the token once, as `plain_text_token` and in `url()`, and dereferences to the stored `Invitation`. Show or email it then: it can't be read back later, and a lost link is replaced with a new one.
- **The email:** `send` emails the link with the `organization::mail.invitation` view, on `laravel::mail`, as "Taylor invited you to join Acme as admin.", the inviter by the `name` column of the user `invited_by` names; put your own at `resources/views/vendor/organization/mail/invitation.html`, where `InvitationMail`'s fields are the view's, `inviter` among them.
- **Lifetime and URL:** `ORGANIZATION_INVITATION_LIFETIME` (7 days) and `ORGANIZATION_INVITATION_URL` with the token (`/invitations/{token}`).
- **Accepting** checks that the invitation is open and unexpired, that an email invitation is for the user's `email`, that they aren't a member already, and the [plan's seats](#plans). The database closes an email invitation or a code in the join's own transaction, so it's used once on any number of servers, and a link revoked meanwhile lets no one in. Joins to one organization take turns under a cache lock too, so two people can't both take its last seat, and someone accepting a link twice at once joins once; across servers that needs a shared cache store, such as `database` or `redis`.
- **Managing:** `decline()` turns down an email invitation or a code, `revoke()` withdraws any kind, and `acme.invitations().filter(Invitation::is_pending())` lists the open ones; neither closes an invitation the database has closed already, as one accepted since the copy was read. Inviting a member, or an address with a pending invitation, is refused.
- **Lapsed:** `Invitation::is_lapsed()` filters those that expired while open, never accepted, declined or revoked, as a code no one used, and `Invitation::lapsed_since(timestamp)` those that lapsed after `timestamp`, as a daily job that follows them up asks: `acme.invitations().filter(Invitation::is_lapsed() & Invitation::kind.eq(InvitationKind::Code))`.

**Codes.** A code is for an app's "join with a code" screen, as a school's letter to parents: whoever types it joins once, with no address to match, and `metadata` carries what the app needs back, as the pupil it's for. Route a lookup and an accept as for a link, with the code in place of the token, and the request, whose user and address the lookups are counted by:

```rust
// GET /codes/{code}, outside Authenticate: what the code joins
pub async fn show(Params(code): Params<String>, request: Request) -> laravel::Result<Json<Value>> {
    let invitation = Invitation::find_by_code_or_fail(&request, &code).await?;  // "park 4821" finds it too
    Ok(Json(json!({ "organization_id": invitation.organization_id, "metadata": invitation.metadata })))
}

// POST /codes/{code}/accept, behind Authenticate
pub async fn accept(user: Authenticated<User>, Params(code): Params<String>, request: Request) -> laravel::Result<Redirect> {
    Invitation::find_by_code_or_fail(&request, &code).await?.accept(&*user).await?;
    Ok(Redirect::to("/dashboard"))
}
```

- **Typing:** four letters and four digits, without `I` and `O`, matched in any case and with or without the dash or spaces. It's shown once, as `plain_text_token`, and `find_by_token` never finds one. The database keeps its HMAC-SHA256 keyed with `APP_KEY`, not a plain hash, since a code is short enough that a copy of the rows would give every code away to whoever tried them all; after a rotation, `APP_PREVIOUS_KEYS` finds the codes made before.
- **Once:** accepting closes it, as an email invitation, and two people accepting one code at once, on any servers, with a shared cache store or without, join once. `revoke()` withdraws it before then, and `ORGANIZATION_INVITATION_LIFETIME` or `expires_in` ends it. `find_by_code` finds open codes alone, so `find_by_code_or_fail` makes a code that's used up, revoked or expired a `404`, `CodeNotFound`, "No open code matches. Check it, or ask for a new one.", and its page names no organization.
- **Guessing:** a code is short, so every lookup counts against the signed-in user's limit, 10 an hour, and the address's, 50 an hour, an IPv6 address by its /64, and past either one is a `429`, on every server with a shared cache store. Change them with the provider's `.invitation_code_limits(Limit::per_hour(5), Limit::per_hour(100))`. A guest's lookups count against the address alone, and someone with many addresses, as a /48 of IPv6 has 65,536 /64s, gets past that: where a code joins something that matters, look codes up behind sign-in too, where each user's limit counts. The address is `request.ip_network()`, the framework's /64 of `request.ip()`, which reads forwarded headers only from its trusted proxies, so trust no more than your load balancer.
- **Listing:** `invitation.kind` is `InvitationKind::Email`, `Link` or `Code`, so `acme.invitations().filter(Invitation::kind.eq(InvitationKind::Code))` lists the codes.

**Joining by email domain.** An organization may let anyone with a verified address at one of its [verified custom domains](#custom-domains) join, without an invitation:

```rust
acme.auto_join("acme.com").await?;                                    // they may join, as Role::Member
acme.auto_join("acme.com").as_role(Role::Admin).at_signup().await?;   // and join by themselves
acme.stop_auto_join("acme.com").await?;

dana.joinable_organizations().await?;   // the organizations open to Dana's address
dana.join(&acme).await?;                // a Member, with the domain's role
```

- The domain has to be verified, or any organization could claim `gmail.com` and collect its users: `auto_join` fails with `DomainNotVerified` until it is.
- So does the user's address, which `HasOrganizations::email_verified` reads from the `email_verified_at` column of the framework's `MustVerifyEmail`; override it when verification lives elsewhere.
- `at_signup` joins a user as soon as their verified address appears: when they sign up verified, as through a social login, or verify it later.
- Joins take a seat of the plan: past the last one, `join` fails with `SeatLimitReached`, and a sign-up just doesn't join.

## The current organization

`IdentifyOrganization` finds the organization a request is for, checks that the signed-in user is a member, and makes it current. Put it after `Authenticate`:

```rust
route.middleware((Authenticate, IdentifyOrganization)).group(|route| {
    route.get("/dashboard", dashboard);                       // the subdomain, header or session
    route.get("/{organization}/projects/{project}", project); // the path
});

pub async fn dashboard(Current(organization): Current<Organization>) -> String { organization.name }
```

It tries each resolver in `ORGANIZATION_RESOLVERS` order, and the first that names an organization decides:

| Resolver | Names the organization by |
| --- | --- |
| `domain` | The host, as one of an organization's [verified custom domains](#custom-domains), such as `app.acme.com` |
| `subdomain` | The host's subdomain of `ORGANIZATION_DOMAIN` (`APP_URL`'s host by default), as the slug in `acme.example.com` |
| `path` | The route's `{organization}` parameter, as the slug |
| `header` | The `X-Organization` header, as the slug, for API clients |
| `session` | What the user last switched to, else their personal organization, else the first they joined |

```rust
Organization::current();                   // the request's organization, or None
Project::current();
user.switch_to(&acme).await?;              // for the session resolver, on `web` routes
user.current_organization().await?;        // the session's, on a page without IdentifyOrganization
Organization::find_by_host(&request.host()).await?; // the host's, in `web` middleware before it
acme.execute(|| async { /* .. */ Ok(()) }).await?; // as Acme, then back
acme.make_current();                       // and Organization::forget_current(), not its database
```

- `make_current` doesn't switch the database [with a database for each](#a-database-for-each-organization), where requests and `execute` do: run the code inside `execute`, as stancl's `tenancy()->initialize()` would.
- A name that matches nothing is a `404`, a guest is a `401`, and a user who isn't a member is a `403` that doesn't name the organization, so trying slugs tells nobody what's behind them.
- A host that isn't a verified custom domain names nothing, so the next resolver decides: `tasks.acme.test` may be the session's organization.
- A route with `{organization}` is for that organization alone: a request whose domain, subdomain or header names another is a `404`, whatever the resolvers' order, so a handler that binds `organization: Organization` itself gets the one the membership check passed. The session isn't compared, since it only falls back.
- With the `subdomain` resolver, set `SESSION_DOMAIN=.example.com`, so the session cookie covers `acme.example.com` too; without it, a browser signed in at `example.com` is a guest there.
- With the `path` resolver, slugs share the URL space with your own routes, and the router prefers fixed segments: an organization slugged `dashboard` would lose `/{organization}` to your `/dashboard`. Put organizations under a prefix, as `/o/{organization}/projects`, or refuse your own routes' names as slugs.
- The route's `{project}` or the `X-Project` header names the current project, within the organization.
- `Current<Organization>` fails closed, with `NoCurrentOrganization`.
- Views get `organization` and `project`. With the `inertia` feature, Inertia pages get what names them as shared props: the organization's `id`, `name`, `slug` and `personal`, and the project's `id`, `name` and `slug`, not their settings.
- Inertia resolves a lazy prop (`inertia::lazy`, `try_lazy`, `defer`, `optional`, `once`) once the route's middleware is done: `Organization::current()` still names the organization, but the request is off [its database](#a-database-for-each-organization) and out of [row-level security](#row-level-security)'s transaction by then. A lazy prop that reads the organization's tables reads them in `execute`:

```rust
pub async fn notes(Current(organization): Current<Organization>) -> Page {
    inertia::render("Notes", props! {
        notes => inertia::try_lazy(move || async move {
            organization.execute(|| Note::scoped().pluck(Note::body)).await
        }),
    })
}
```

- A queued job runs in the organization and project it was dispatched in when its `middleware` returns `InOrganization`. Its payload carries their keys alone, and each attempt reads them again, so the job sees them as they are when it runs. When either has been trashed or deleted since, the job fails for good with `TenantGone`, as a job whose model is gone fails, and with `Suspended` when the organization is suspended. A job without `InOrganization` runs in no organization, and its scoped queries fail with `JobNotInOrganization`.

```rust
#[job]
impl SendInvoices {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(self) -> laravel::Result<()> {
        for invoice in Invoice::scoped().get().await? { /* .. */ }
        Ok(())
    }
}
```
- It runs on that organization's database, and with row-level security in its transaction, whatever is current where it runs: inside `execute`'s work too, as a `sync` job and a test's `app.job(..)` do.
- A job's `failed` hook runs outside its middleware, as in Laravel, so in no organization. `InOrganization::run(|| ..)` runs the hook's work in the organization and project the job was dispatched in, on its database, a trashed or suspended one's too, as the job may have failed for that; it fails with `TenantGone` once the organization is deleted. `Organization::dispatched_in()` is that organization's key, from the job's payload, so a job needn't carry an `organization_id` of its own:

```rust
#[job]
impl BuildExport {
    fn middleware(&self) -> InOrganization {
        InOrganization
    }

    async fn handle(self) -> laravel::Result<()> { /* .. */ Ok(()) }

    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        InOrganization::run(|| async {
            let mut export = Export::scoped().find_or_fail(self.export_id).await?;
            update!(export { failed: true }).await?;
            Ok(())
        })
        .await
    }
}
```
- Instead of failing, `InOrganization.delete_when_missing()` deletes a job whose organization or project is trashed or deleted, as Laravel's `$deleteWhenMissingModels` does, and `InOrganization.release_when_suspended(10.minutes())` puts one back on the queue while its organization is suspended; a job may use both. A release counts toward the job's tries, as in Laravel, so give such a job a window, as `#[job(retry_for = 1.days())]`, or `tries`: with the default single try, it fails for good on the run after its release.
- `execute`'s organization is current for its work alone: `execute`s at once, as `join_all` over organizations runs them, each see their own, and so do the jobs they dispatch and their log lines. Its work returns a `laravel::Result`, as `db::transaction`'s callback does, and `organization.execute` and `project.execute` both return it.
- An event dispatched inside `execute` in a transaction, as with row-level security or a `db::transaction` in the work, waits for the commit, and on laravel-rust 0.7.0 its listeners run then, after `execute`'s work and outside its organization. An `InOrganization` queued listener runs in no organization. When the transaction is an outer one, as a request's or an `InOrganization` job's with row-level security around `globex.execute(..)`, or a `db::transaction` of your own around it, Globex's event's listeners run in **the outer organization**, Acme's. That holds for listeners that aren't queued too. So run them at dispatch, inside `execute`. Register a queued listener with `events.listen_at_dispatch(SendReceipt)` in `with_events`: its job is made as the event is dispatched, and is still pushed only once the transaction commits, or dropped if it rolls back. A `#[listener(queued)]` in your `app` crate registers itself, so `listen_at_dispatch` would run it twice: mark its event `#[event(at_dispatch)]` instead, which runs the event's other listeners at dispatch too, inside the transaction, where their error fails the dispatch.
- Work for every organization, as stancl's `tenants:run` does it, as a scheduled command's, is `execute` in a loop over the organizations that aren't trashed or suspended:

```rust
let active = Organization::deleted_at.is_null() & Organization::suspended_at.is_null();
for organization in Organization::query().filter(active).get().await? {
    organization.execute(expire_stale_requests).await?;
}
```

- **API clients** authenticate with a bearer token, as [laravel-sanctum](https://crates.io/crates/laravel-sanctum)'s, and name the organization with the `X-Organization` header. `IdentifyOrganization` checks the token's user as it does the session's, so put it after Sanctum's `authenticate::<User>()`; without a session, a request that names no organization is a `404`, and a token of someone who isn't a member a `403`:

```rust
// Cargo.toml: laravel-sanctum, once it has a release for laravel-rust 0.7 (0.6.0 is for 0.5), with
// `impl laravel_sanctum::HasApiTokens for User { type Token = laravel_sanctum::PersonalAccessToken; }`
// (its token model takes an `i64` key, which the package takes too)
use laravel_sanctum::authenticate;

// routes/api.rs: curl -H "Authorization: Bearer $TOKEN" -H "X-Organization: acme" localhost:8000/api/invoices
route.middleware((authenticate::<User>(), IdentifyOrganization)).group(|route| {
    route.get("/invoices", invoices::index);
});
```

  Any `RequestGuard` of your own, behind `Authenticate::via::<YourGuard>()`, works the same way.

- A task spawned with `laravel::task::spawn` shares the request's context, so it runs in the request's organization. One spawned inside `execute` doesn't run in `execute`'s: call `execute` inside the task. `without_organization_scope` doesn't carry into spawned tasks, nor into futures running beside it.

### Routes before sign-in

Routes before sign-in, as the login form, SSO and metadata, take `IdentifyOrganization::guests()`. It finds the organization by its domain, subdomain, path or header, not the session's, asks for no user or membership, and makes it current, as for members:

```rust
route.middleware(IdentifyOrganization::guests()).group(|route| {
    route.get("/login", login_form);
    route.get("/saml/metadata", metadata);
});

pub async fn login_form(Current(organization): Current<Organization>) -> String {
    format!("Sign in to {}", organization.name)
}
```

- A request that names no organization, or names one that doesn't exist or is trashed, is a `404`, and a suspended organization is the `403` `Suspended`.
- The route's `{project}` names the current project, not the `X-Project` header, so a visitor who guesses a project's slug learns nothing of it.
- Views, Inertia props, log lines and queries get the organization, as behind `IdentifyOrganization`: its scoped models' rows, its database with [a database for each](#a-database-for-each-organization), and its row-level security.
- Signing in members kept in each organization's database, after it: [Members in each organization's database](#members-in-each-organizations-database).
- The application's own routes, as its sign-up and its owners' login, take neither middleware. One on a path that an organization's route has too, as `/login`, goes in a group with the central domain, as stancl's `central_domains` does, since the router prefers a route with a domain: `route.domain("example.com").group(|route| { route.get("/login", central_login); })`.

## Scoped models

Mark a model whose rows belong to an organization with `#[belongs_to_organization]`, or to a project with `#[belongs_to_project]`, above `#[model]`. It needs a `pub organization_id: i64` (or `project_id`) column:

```rust
use laravel::model::{create, model, update};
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

- **Reads, updates and deletes** start from `Invoice::scoped()`, which keeps the current organization's rows. For a relation or an eager load, filter with `Invoice::tenant_scope()`: `dana.invoices().filter(Invoice::tenant_scope())`, or `User::invoices.query(|q| q.filter(Invoice::tenant_scope()))`.
- **Creates** fill in the current organization. A create that names another one fails with `CrossTenantWrite`; outside any organization, as in a seeder, a create names its own.
- **Inserts** that run no hooks, `Invoice::insert(rows)` and `db::table("invoices").insert(..)`, fail with `UnscopedInsert` inside an organization. Create many rows with `create!([Invoice { .. }, Invoice { .. }])`, which fills it in, or insert inside `without_organization_scope(..)`, naming each row's. Outside any organization, as in a seeder, an insert names its own. Upserts, `insert_or_ignore` and `REPLACE`, which skip or overwrite whichever row they conflict with, need `without_organization_scope` everywhere.
- **A model's own writes**, `update!(invoice { .. })` and `invoice.delete()`, check that the model and the row with its key are the current organization's, so a model built by hand, or from input, can't name another organization's row.
- **No current organization fails closed:** `Invoice::scoped()` and creates fail with `NoCurrentOrganization` instead of reading or writing every row.
- **Crossing organizations is explicit:** `Invoice::without_organization_scope()` reads every organization's rows, and `without_organization_scope(async { .. })` lets the code inside read and write across them.
- **Route binding:** take `Scoped(invoice): Scoped<Invoice>` rather than `invoice: Invoice`. It finds the row by key within the organization, so another organization's key is a `404`.
- **Project models** do the same with the current project, and `Task::without_project_scope()` reads every project's rows in the current organization.
- **Hooks of your own:** a model with `#[model(hooks)]` calls `laravel_organization::hooks::{creating, updating, deleting}` from them, last, awaiting `updating` and `deleting`: what they check lets through only the write right after them.

**Validation.** The framework's `unique` and `exists` rules take the model's `tenant_scope()` as their filter, so an invoice number has to be unique in its organization only, and a customer has to be one of the organization's:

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

In a `rules` function, `Rule::unique_in_organization` and `Rule::exists_in_organization` from `OrganizationRules`, in the prelude, are the same rules: the framework's `Unique` and `Exists` builders, filtered. An edit form keeps its row's own value with `ignore`, by the row's key:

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

The rules read the current project's rows for a project model, and fail with `NoCurrentOrganization` with no tenant current.

**How the scope is enforced.** In short, and in full in [`docs/scoping.md`](docs/scoping.md):

- `#[model]` gives a package no hook into the reads it generates, so the scope can't be added to `Invoice::all()`.
- Instead, a guard checks every select, update and delete of a scoped table before it runs. One whose condition doesn't compare the tenant column fails with `UnscopedQuery`, naming the model and the fix.
- Hooks fill in and check the tenant on every model write; an insert that ran no hook fails with `UnscopedInsert`.
- The guard reads each driver's SQL alike, and SQL written by hand. CI runs the suite on SQLite, PostgreSQL 16 and MySQL 8.4.

## Row-level security

On PostgreSQL, the database can keep the organizations apart too, behind the guard. Turn it on for a scoped model's table in a migration, and for requests in `src/app.rs`:

```rust
// database/migrations/2026_12_12_000000_secure_invoices.rs
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    laravel_organization::rls::enable(tx, "invoices").await
}

// src/app.rs
providers.add(OrganizationServiceProvider::<User>::new().row_level_security());
```

- `rls::enable` adds a policy that keeps the rows of the organization the setting `laravel_organization.organization_id` names; a project model's are its organization's projects'. When it names none, a query of the table fails, with "No organization is set for row-level security, which protects `invoices`: run this inside `organization.execute(..)`, a request behind `IdentifyOrganization` or ..", rather than come back empty, so code that needs `execute` or `rls::bypass` is found the first time it runs.
- With `row_level_security()`, each request behind `IdentifyOrganization` runs in a transaction that sets it first, so even a query inside `without_organization_scope` gets only the request's organization's rows, and a write of another's is refused. Each attempt of a job with `InOrganization`, `execute`'s work, a purge and an export run in one too, and roll back when they fail.
- A request that ends in an error rolls back what it wrote, as Laravel's `DB::transaction` does for an exception: a handler's `Err`, as `abort(..)`, a failed validation or a `?`, or a panic. A response the handler returns commits, whatever its status. A write that must stand when the request fails, as a sign-in link claimed so it works once or a count of failed attempts, calls `rls::commit_even_on_error()` once it's written, so the request commits whatever it ends in, with all it wrote, but for a panic; or it answers with its own `4xx` response rather than an error. With a `database` cache store on the default connection, the cache's writes, a rate limit's counts among them, are in the request's transaction too: a code lookup calls it, so its count stands; `MemberAuth`'s `attempt` calls it for a failed login too, so a `Throttle` on its route counts as well; for counts of your own, call it too, or keep the cache on Redis. The framework's own limits don't: behind `IdentifyOrganization`, a `database` cache store loses the count of every failed `Auth::attempt`, and of every failed request past a `Throttle` middleware, so neither refuses. Call it first in such a handler:

  ```rust
  pub async fn login(auth: Auth<User>, Valid(form): Valid<Login>) -> laravel::Result<Redirect> {
      rls::commit_even_on_error(); // or the failed attempt isn't counted
      auth.attempt(&form.email, &form.password).await?;
      Ok(Redirect::to("/"))
  }
  ```

  A request refused before the handler runs, as one that fails validation, still counts nothing against a `Throttle`.
- Code that reads or writes across organizations, as a scheduled command, a job without `InOrganization`, a request outside `IdentifyOrganization`, a seeder or a data migration, runs inside `rls::bypass`, which turns the policy and the guard off for its work; without it, its queries of a protected table fail. An `execute` inside it is held to its organization again:

```rust
// A scheduled command: which organizations have reminders due, then each one's, in it
let due = rls::bypass(|| Reminder::query().filter(Reminder::due_at.is_past()).pluck(Reminder::organization_id)).await?;
for organization in Organization::query().filter(Organization::id.is_in(due)).get().await? {
    organization.execute(send_reminders).await?;
}
```

- `rls::disable` turns it off again. Both do nothing on MySQL and SQLite, so one migration serves every database, where `rls::bypass` is `without_organization_scope`.
- Superusers and `BYPASSRLS` roles still see every row, so the application's role is neither; a role that migrates or backs up the database may be. A server that starts with `row_level_security()` logs a warning when its role is one, when a table still has the policy from before 0.4, when a table's policy doesn't apply to it, as row-level security was turned off for the table, or not forced on one the role owns, and when a scoped model's table has no policy, as `rls::enable` never ran for it. The Docker image's `postgres` is a superuser, so the application connects as a role of its own that owns the database, with `CREATEDB` for the copies `refresh_database` makes in tests:

```sql
CREATE ROLE app LOGIN PASSWORD 'secret' CREATEDB;   -- NOSUPERUSER NOBYPASSRLS, the defaults
ALTER DATABASE app OWNER TO app;
```

- **Refuse to start instead of warning**, so a `DATABASE_URL` left on the hosting provider's owner role, or a scoped table left out of the `rls::enable` migrations, fails the deploy, naming each such table, with `require_row_level_security()` in place of `row_level_security()`, or `ORGANIZATION_REQUIRE_RLS=true` in production's environment. A command that must run as the owner, as `migrate`, starts with `ORGANIZATION_REQUIRE_RLS=false`, which also lets a development database's superuser start. Warning stays the default; turn it on in production. It does nothing on MySQL and SQLite.

```rust
providers.add(OrganizationServiceProvider::<User>::new().require_row_level_security());
```

```shell
ORGANIZATION_REQUIRE_RLS=false DATABASE_URL=postgres://owner:..@db/app laravel migrate --force
```

- The package's own tables, `projects` among them, take no policy, as the middleware reads them before it sets the organization. The rest of its limits: [`docs/scoping.md`](docs/scoping.md#row-level-security).

## A database for each organization

`DatabasePerOrganization` gives each organization a database of its own, on the default connection's server, for the tables of your scoped models and of the models each organization has alone, as stancl/tenancy's multi-database mode does:

```rust
// src/app.rs
laravel::db::migrations!(fn tenant_migrations = "database/tenant");

providers.add(OrganizationServiceProvider::<User>::new().isolation(
    DatabasePerOrganization::new().migrations(tenant_migrations()),
));
```

- Each organization's database, `{database}_organization{id}` beside the default connection's, as `app_organization7`, or a SQLite file beside its file, is created and migrated with `database/tenant` when the organization is created, and dropped when it's purged. On PostgreSQL, the drop ends the application role's own connections to it and waits a few seconds for the others, as an autovacuum worker's, so the role needs neither a superuser nor `pg_signal_backend`. No copy of the central database that the framework's `refresh_database` gives a test has such a name, and [in a test](#testing-with-a-database-for-each-organization) each organization's is named after the test's copy. `.database(|organization| ..)` names them yourself, from what never changes and is never another organization's, as the id: a name from the slug follows a rename to another database, and gives the old one, rows and all, to the next organization that takes the slug.
- The organization's database is made, migrated and seeded before `create!` returns, in the request, command or job that creates the organization, so a sign-up takes longer with every migration of `database/tenant`, as stancl's pipeline does when it isn't queued.
- Requests behind `IdentifyOrganization` or [`IdentifyOrganization::guests()`](#routes-before-sign-in), and `execute`, run with the organization's database as their default connection, registered as `organization_{id}`, so `create!(Invoice { .. })` and `Invoice::scoped()` go there.
- The scope's guard is off, since each database has one organization's rows; scoped models still fill in and check their tenant column. Another guard keeps [each organization's tables to its database](#tables-only-in-each-organizations-database).
- The default connection needs a URL, as `DATABASE_URL` gives it, to make the others from: the application doesn't start otherwise.
- The tables in `database/tenant` can't have foreign keys to central tables, such as `organizations`, since they're in another database.
- Row-level security keeps organizations apart within one database, so `row_level_security()` stops an application with a database for each from starting.

### Migrations and seeding

`laravel organization:migrate` brings every organization's database up to date, as after a deploy that adds a migration: it creates any that are missing and runs their pending migrations. `migrations!` compiles the migrations into the binary, so have `build.rs` watch the directory, as it does `database/migrations`, or a new file there is left out until another change rebuilds the crate:

```rust
// build.rs
println!("cargo::rerun-if-changed=database/tenant");
```

```shell
laravel organization:migrate                        # every organization's database
laravel organization:migrate --organization acme    # Acme's alone
laravel organization:migrate --seed --parallel 4    # with the seeder too, four at a time
```

- Every server of a deploy may run it at once: one server at a time migrates each organization's database, under a lock on the central database named after it, PostgreSQL's advisory lock or MySQL's `GET_LOCK`, or on SQLite a `.lock` file beside the organization's file. The listener that makes a new organization's database takes the same lock, so a sign-up during a deploy waits for the command rather than failing on a table it made.
- One organization's failure doesn't stop the others: they're migrated, then the command names each organization that failed and why, and exits non-zero, so the deploy hook sees it. Fix them and run it again.
- `.seeder(..)` takes a `#[seeder]` function for each organization's database. It runs as the organization, in a transaction on its database, after a new organization's migrations, and on every organization's with `--seed`, so write it to run again, with `first_or_create`:

```rust
#[seeder]
pub async fn tenant() -> laravel::Result<()> {
    Category::first_or_create(Category::name.eq("General"), create!(Category { .. })).await?;
    Ok(())
}

DatabasePerOrganization::new()
    .migrations(tenant_migrations())
    .seeder(tenant)
```

- `laravel db:seed` runs every seeder in one transaction, and an organization it creates gets its database only once that commits, so a seeder that creates Acme and then writes in Acme's database fails with "database `app_organization1` does not exist". Seed the organizations in `db:seed`, and their rows in `.seeder(..)`, which runs in each new organization's database once it's made, or in a command of your own, which creates outside a transaction:

```rust
// database/seeders/mod.rs: `laravel db:seed` creates the organizations...
#[seeder]
pub async fn run() -> laravel::Result<()> {
    let owner = User::first_where(User::email.eq("owner@example.com")).await?.unwrap();
    create!(Organization { name: "Acme", owner_id: owner.id }).await?;
    Ok(())
}

// ...and `.seeder(tenant)` gives each its rows, in its database, once `db:seed` commits.
#[seeder]
pub async fn tenant() -> laravel::Result<()> {
    let organization = Organization::current().expect("the seeder runs as the organization");
    let email = format!("admin@{}.test", organization.slug);
    let password = laravel::hash::make("password").await?;
    Member::first_or_create(Member::email.eq(email.as_str()), create!(Member { email: email.as_str(), password })).await?;
    Ok(())
}
```

### Tables only in each organization's database

A plain model whose table is in each organization's database, with no `organization_id`, takes `#[in_organization_database]` above `#[model]`; scoped models' tables count already. A query of one on another database fails, rather than read a central table of the same name:

```rust
#[in_organization_database]
#[model]
pub struct Category {            // a plain model, in each organization's database
    pub id: i64,
    pub name: String,
}

Category::query().get().await?;              // in a request or `execute`: the organization's categories
central(|| Category::query().get()).await?;  // Err(NotInOrganizationDatabase { table: "categories" })
```

- Outside any organization, as in a command without `execute`, a query of one on the central database fails with `NoCurrentOrganization`, or `JobNotInOrganization` in a job dispatched inside one without `InOrganization`. Inside an organization, a query of one on any database but its own fails with `NotInOrganizationDatabase`, a `500`: the central one, inside `central`, or another organization's, through a model read there. A connection made with `db::manager().connect(..)`, as a new organization's migrations run on, and `without_organization_scope` get through.
- The guard knows a query's table, not its model, so an organization's table can't have the name of a central table that the application still queries. The user model's, one of the package's, or one of the framework's database stores that the application uses stops the application from starting: the queue's `jobs`, `failed_jobs` and batches', the cache's `cache` and `cache_locks`, `sessions`, `features` and the workflow store's, with the variable that renames the store's, as `DB_QUEUE_TABLE`. Any other's central queries would fail. Rename one of the two, the organization's with a migration that `organization:migrate` runs.
- An organization's [export](#lifecycle) has every row of these tables, from its database.

### The central database

The central database keeps the users, the package's tables and the framework's, and the package's own queries go to it whatever the default. Your code reaches it from inside an organization with `central`:

```rust
use laravel_organization::prelude::*; // `central` and `Current` with the rest

pub async fn show(Current(organization): Current<Organization>) -> laravel::Result<Json<Value>> {
    let invoices = Invoice::scoped().get().await?;                             // Acme's database
    let owner = central(|| User::find_or_fail(organization.owner_id)).await?;  // the central one
    // ..
}
```

- The framework's database stores stay central: the provider points each one that names no connection at the central connection, so the cache and its locks, the queue, failed jobs, batches, feature flags, workflows and database sessions are shared by every organization and server. So are their keys: a value `laravel::cache::put("stats", ..)` caches in Acme's request, Globex's reads, and a rate limit's key counts for every organization. Keep an organization's values under its own keys, with [`cache()`](#beyond-the-database), as `laravel_organization::cache()?.put("stats", ..)`, or its id in the key. A connection you name, in the environment as `DB_CACHE_CONNECTION` or in `with_config`, stays. A config section you build yourself, as `#[config::section] fn cache(..)`, replaces the provider's, so name its stores' connection there.
- On MySQL, keep the cache on Redis when many servers take one lock at once, as joins to one organization do: the framework's database lock can deadlock there.

### Queued jobs

Queue workers register every organization's connection when they start, and again every minute, and the server that creates an organization registers its own; registering opens nothing. A worker reads a job's models again from the connections they were read from, `organization_{id}`, before the job's middleware runs, so a job carrying a model of an organization created in the last minute can still fail on another worker, with "database connection `organization_7` isn't defined". So jobs carry keys, as they must with a shared database, and read their models in `handle`, once `InOrganization` switched the database:

```rust
#[derive(Queueable)]
pub struct SendReport {
    pub report_id: i64,
}
```

### Members in each organization's database

Members kept in each organization's database, as stancl's tenant `users`, are a model of yours that derives `Authenticatable`. Its table can't be `users`, the central user model's, as the [guard](#tables-only-in-each-organizations-database) tells tables apart by name: rename the organizations' table with a migration in `database/tenant`, which `organization:migrate` runs, or the central one.

```rust
// database/tenant/2026_12_20_000000_rename_users_to_members.rs
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema().rename("users", "members").await
}

// src/models/member.rs
#[in_organization_database]
#[model]
#[derive(Authenticatable)]
pub struct Member {
    pub id: i64,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
}
```

They sign in with the package's members guard, since Laravel Rust has one session guard, for the central users. Register the model with `.members::<Member>()`, sign members in and out with `MemberAuth<Member>`, as `Auth<User>` does users, and put `AuthenticateMember` on their routes, as `Authenticate` on users':

```rust
// src/app.rs
providers.add(
    OrganizationServiceProvider::<User>::new()
        .isolation(DatabasePerOrganization::new().migrations(tenant_migrations()))
        .members::<Member>(),
);

// src/routes/web.rs
route.middleware(IdentifyOrganization::guests()).group(|route| {
    route.get("/login", login_form);
    route.post("/login", login);
    route.post("/logout", logout);
    route.middleware(AuthenticateMember).group(|route| {
        route.get("/", dashboard);
    });
});

// src/http/handlers/members.rs
#[laravel::input]
#[validate(anyone)]
pub struct MemberLogin {
    #[validate(required, email)]
    email: String,
    #[validate(required)]
    password: Password,
}

pub async fn login(auth: MemberAuth<Member>, Valid(form): Valid<MemberLogin>) -> laravel::Result<Redirect> {
    auth.attempt(&form.email, &form.password).await?; // or `auth.login(&member)?` once SSO says who
    Ok(Redirect::intended(dashboard, ()))
}

pub async fn logout(auth: MemberAuth<Member>) -> laravel::Result<Redirect> {
    auth.logout()?;
    Ok(Redirect::to("/login"))
}

pub async fn dashboard(Authenticated(member): Authenticated<Member>) -> String {
    format!("Hello, {}", member.email)
}
```

- `attempt` finds the member by their `email`, or the field marked `#[auth(username)]`, in the current organization, and checks the password, taking as long when no member has it. A failed attempt is the validation error "These credentials do not match our records." on that field. Logins are throttled as `Auth`'s `attempt` throttles them: five a minute for a login from one client network, each organization counting its own, then "Too many login attempts." with a `429` and the framework's `LoginThrottled` event. A right password clears the count. `auth.attempt(..).throttle(Limit::per_minute(3))` sets another limit, and `.without_throttling()` turns it off.
- Keep a `Throttle` middleware on the members' login route too, as `route.post("/login", login).middleware(Throttle::per_minute(30))`. The two limits differ: `attempt`'s counts one member's login, and the route's counts an address across all logins, which stops one password being tried against every email.
- With row-level security and a `database` cache store, an `attempt` inside `organization.execute(..)` or `db::transaction` rolls its count back when it fails: put the login behind `IdentifyOrganization::guests()`, or keep the cache on Redis.
- Each organization's members are numbered from 1, so the session keeps a member's key under the organization they signed in to, and the guard reads the current organization's alone. The sign-in binds the session to the organization too, as `ScopeSession` does, so the same session at another organization's member routes or login is the `403` `SessionOfAnotherOrganization`: a member signed in to Acme is refused at Globex until they sign out, even with a cookie that every subdomain shares, as with `SESSION_DOMAIN=.example.com`.
- The sign-in gives the session a new id, which prevents session fixation, and a new password signs the member out of their other sessions, as the framework's session guard does.
- `logout` ends the session. Keep the sign-out route out of `AuthenticateMember`, so a session refused there can end.
- A browser guest at a member route goes to the organization's own `/login`, on its host, and back to the page with `Redirect::intended` after signing in; the application's `#[auth::page(login)]` is for its users. A JSON client gets a `401`. On routes the `path` resolver names, `AuthenticateMember::redirect_guests_to("/o/{organization}/login")` sends guests to the organization's login there, `{organization}` its slug.
- In a [shared database](#scoped-models), members are a `#[belongs_to_organization]` model, with an `organization_id`, and sign in to theirs alone the same way. A model kept in one table for every organization, without it, stops the application from starting there, as it would sign each member in to all of them.
- Central users' routes take none of this, since they switch organizations in one session.
- The package's members are the central users' memberships, so `organization:list`'s Members column and `organization.members()` count those, as the owner, not the members in each organization's database.

### Pools and connections

Each organization's connection pool has 1 connection, closed after a minute unused, on every server, whatever the central pool's size. `.pool(..)` sizes them, starting from that, with the framework's connection builder:

```rust
DatabasePerOrganization::new()
    .migrations(tenant_migrations())
    .pool(|pool| pool.max_connections(3).idle_timeout(5.minutes()))
```

- A server holds one connection for each organization it served in the last minute, beside the central pool, 10 or `DB_MAX_CONNECTIONS`. Keep `servers × (central pool + each organization's pool × organizations a server serves at once)` under the database's `max_connections`, 100 by default on PostgreSQL and 151 on MySQL: past it, the database refuses connections and requests fail with 500s. Two servers serving 40 organizations in a minute hold up to 2 × (10 + 40) = 100. A server logs a warning when it starts if it alone could pass it, with every organization served at once.
- Requests to one organization on one server take turns on its connection, and a transaction holds it until it ends: give an organization's pool more connections for long transactions or many requests at once to it.
- With many organizations active at once, put PgBouncer in transaction mode in front of PostgreSQL: the servers' connections then count against its `max_client_conn`, and its own pool is what PostgreSQL holds.
- A reader or writer of the default connection given by URL, as `DB_WRITE_URL` or a URL in `DB_READ_HOSTS`, is pointed at each organization's database too.

## Plans

A plan has seats, counting the owner, and limits of any name. List the plans; an organization's is the one its `plan` setting names, else the first:

```rust
OrganizationServiceProvider::<User>::new().plans([
    Plan::new("free").seats(3).max("projects", 1),
    Plan::new("pro").seats(25).max("projects", 20),
])

acme.settings_mut().set("plan", "pro").await?;
```

Check your own limits the same way, as a `Gate` does:

```rust
let plan = acme.plan().await?;
plan.limit("projects");                       // Some(1); None for no limit
plan.allows("projects", 2);                   // false
plan.authorize("invoices", count + 1)?;       // Err(PlanLimitReached) past `max("invoices", ..)`
```

- The package checks `seats` when a member joins, by invitation, link, `add_member` or `join`, and `projects` when a project is created or restored, counting those not trashed.
- The `projects` limit holds across servers: each project not trashed takes a place in the plan, claimed before the project is written, so of creates or restores at once for the last place one gets it and the others fail with `PlanLimitReached`, inside a transaction too, as a request with [row-level security](#row-level-security) runs in. A create that fails after its claim, as one whose slug is taken, holds its place for a minute.
- Past a limit, it fails with `PlanLimitReached` (`SeatLimitReached` for seats), a `403` whose message names the plan and the limit and tells the user to remove one or upgrade the plan. What you can do, as raising the limit in your `PlanProvider`, is in the error's `Debug` and in the log, at `debug`.
- With no plans, every organization is on `Plan::unlimited()`.
- The `plan` setting sits beside the organization's other settings: if your app lets its admins change settings, they could pick their own plan, so keep plans in a `PlanProvider` of your own, as below.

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

## Settings and feature flags

`settings()`, from `HasSettings` in the prelude, reads an organization's or project's `settings` column by dot path, as the type you ask for, a struct of your own too, and `settings_mut()` changes it:

```rust
acme.settings_mut().set("billing.currency", "EUR").await?;          // saves the organization
let currency: Option<String> = acme.settings().get("billing.currency")?;
let seats: u32 = acme.settings().get_or("billing.seats", 5)?;
let billing: Billing = acme.settings().get("billing")?.unwrap_or_default();
acme.settings().has("billing.currency");
acme.settings_mut().forget("billing.currency").await?;
website.settings_mut().set("theme", "dark").await?;                 // a project's own
```

- `settings()` reads from a shared reference; `settings_mut()` borrows the model mutably, since `set` and `forget` save it.
- `set` and `forget` change the settings as the database has them, with the row locked, so requests on any servers that set different keys at once keep every one, and the model is then the row as saved.
- A value that doesn't decode as the type asked for fails with `InvalidSetting`, naming the key.

**Feature flags.** Organizations and projects are scopes for the framework's feature flags, as a team is in its guide: a `#[flag]` that takes `&Organization` is checked and changed per organization, and kept as `Organization|{id}` in the application's `FEATURE_STORE`. With the `database` store, the default, add the framework's `features` table: a migration whose body is `laravel::feature::table!();`.

```rust
#[flag]
pub fn new_billing(organization: &Organization) -> bool {
    !organization.personal
}

acme.features().active(features::new_billing).await?;
acme.features().activate(features::new_billing).await?;             // Acme only
Organization::current().features().active(features::new_billing).await?; // no organization: a guest
```

## Lifecycle

Suspend an organization, export its data, trash it, or purge it.

```rust
acme.suspend().await?;      // its requests get a 403 page: "Acme is suspended. Ask its owner, or support, .."
acme.unsuspend().await?;
acme.suspended();           // bool

let export = acme.export().await?;                   // JSON: every row of Acme, keyed by table
let file = acme.export().store("exports/acme.json").await?;   // written to the default disk instead
let file = acme.export().disk("s3").await?;          // or to another, among Acme's files, at file.path
let zip = acme.export().with_files().await?;         // a zip of the JSON and its files, at zip.path
let url = zip.temporary_url(24.hours()).await?;      // a signed download, for its owner's email
let zip = acme.export().decrypting(Note::body).with_files().await?;   // notes its key encrypted, readable
let zip = acme.export().with_files().encrypted().disk("s3").await?;   // encrypted with Acme's key
let download = zip.download().await?;                // a response, decrypted as it's sent

acme.trash().await?;        // the daily organization:purge purges it after ORGANIZATION_PURGE_AFTER_DAYS (30)
acme.restore().await?;      // before then
acme.purge().await?;        // now
```

- **Suspended:** `IdentifyOrganization` refuses its members with the framework's `403` page, which shows the error's message, so it reads the same with MiniJinja and Inertia; `resources/views/errors/403.html` restyles it. Someone who isn't a member gets `NotAMember`, as before, and doesn't learn that it's suspended.
- **Trashed:** soft deleted, so it resolves to no request and lists in no user's organizations. `delete()` instead removes the row and, through foreign keys, everything that belongs to it.
- **Purged:** deleted with its [key](#beyond-the-database), memberships, invitations, projects and every scoped model's rows, project models' first, its files on the default disk, and, with the `database` feature store, its and its projects' feature flag values, when the store's table is there. A scoped table doesn't need `cascade_on_delete`: a table whose rows another table's foreign key holds up is purged again after that one. The provider schedules `organization:purge` daily, on one runner.
- **Exported:** the organization, its `memberships` and `invitations`, each scoped model's table and, with [a database for each](#a-database-for-each-organization), each [`#[in_organization_database]`](#tables-only-in-each-organizations-database) model's table there, every row serialized through its model, so `#[serde(skip)]` columns, such as an invitation's token hash, stay out.
- **Written to a disk:** `.store(path)` and `.disk(name)` write it to a file, and await to an `ExportFile`, its `disk` and `path`. `.disk(name)` without `.store(path)` writes it among the organization's files, at `organizations/{id}/exports/{random}.json`, so a purge deletes it with them, and no other export is ever written there, so a URL signed for one never serves another, as a path from the slug would after a rename. `OrganizationExported` carries the path too.
- **Exported with files:** `with_files()` writes a zip of `export.json` and each of the organization's files on the default disk under `files/`, as `files/invoices/1001.pdf`, but for its earlier exports under `exports/`, to `organizations/{id}/exports/{random}.zip` there, as the JSON's, or `.store(path)` and `.disk(name)`. It streams each file into the zip a chunk at a time, stored as it is, since PDFs and images are compressed already, so an organization's files needn't fit in memory; a zip past 4 GiB or 65,535 files fails, as it has no ZIP64.
- **Downloaded:** an `ExportFile`'s `temporary_url(expiration)` is its download until then, named `{slug}.zip` or `{slug}.json`: S3's presigned URL, or an app-signed one on a local disk with a URL. `download()` is the response that sends it, from a handler, read from the disk a chunk at a time.
- **Encrypted:** `.encrypted()` writes the JSON or the zip encrypted with the organization's [key](#beyond-the-database), as `storage().encrypted()` writes a file, a chunk at a time as the zip is made, so the export is never on the disk, or a bucket, in the clear. It decrypts only at its path, for its organization, so one changed, cut short or copied elsewhere fails. It has no `temporary_url`, which would download it encrypted: a handler answers with `file.download().await`, which decrypts it a chunk at a time as it's sent, so neither the zip nor its plaintext is ever whole in memory, a few 64 KiB chunks for each download, nor written anywhere, and a zip up to its 4 GiB downloads as a small one does. A change in its first chunk fails the request, a `500`; one further on ends the response early, so the browser marks the download as failed rather than save part of it. An `ExportFile` is `Serialize` and `Deserialize`, so the application keeps it, in a row or a job, until it's downloaded; `download()` refuses, with a `403`, while another organization is current, so a route that found another organization's export doesn't send it. Never build one from a request, whose path could name any file on the disk:

  ```rust
  #[belongs_to_organization]
  #[model]
  pub struct FamilyExport { pub id: i64, pub organization_id: i64, pub file: Json<ExportFile> }

  // In the job: write it, and keep where it is
  let zip = family.export().with_files().encrypted().disk("s3").await?;
  family.execute(|| create!(FamilyExport { file: Json(zip) })).await?;

  // In a route behind `IdentifyOrganization`, for the family's members
  pub async fn download(Scoped(export): Scoped<FamilyExport>) -> laravel::Result<Download> {
      export.file.download().await
  }
  ```
- **Decrypted:** what the application encrypted with the organization's [key](#beyond-the-database) is exported as it's stored, which its owner can't read, as the key never leaves. `.decrypting(Note::body)` decrypts that column in the export, the zip's `export.json` too, once for each such column; a value the key didn't encrypt fails the export, naming the column. Files go in as they're stored, encrypted ones too.

**A trashed project** is out of `Project::scoped()` and resolves to no `{project}` route, so a route that restores it names it by its key, from `Project::only_trashed()`:

```rust
// POST /o/{organization}/trashed-projects/{id}/restore, behind IdentifyOrganization
pub async fn restore(Params((_, id)): Params<(String, i64)>) -> laravel::Result<Json<Project>> {
    let mut project = Project::only_trashed().find_or_fail(id).await?;
    project.restore().await?;   // PlanLimitReached, a 403, when the plan has no place left
    Ok(Json(project))
}
```

## Custom domains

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

**Your own record name.** By default the record names this package. To have your customers publish your application's name instead, set it on the provider, or with `ORGANIZATION_VERIFICATION_RECORD` and `ORGANIZATION_VERIFICATION_PREFIX`, which override the provider:

```rust
providers.add(
    OrganizationServiceProvider::<User>::new()
        .verification_record("_acme-verify", "acme-verification="),
);
// _acme-verify.app.customer.com TXT "acme-verification=4f9c.."
```

`txt_record()` gives the configured record, and `verify()` and the daily check look it up. A record under the default name, with the default prefix, still counts, so domains verified or pending before you renamed it keep working. Only the default is remembered: if you change from one name of your own to another, a domain pending under the old one stays pending until its organization publishes the new record, and a verified one is unverified by the next daily check unless it has been published by then. So pick the name before customers add domains.

- The provider schedules `organization:verify-domains` daily, which checks every domain again: one whose record is gone is unverified, and one whose lookup fails stays as it was.
- Several organizations may add the same domain, so nobody can squat one and block its owner, but only one may have it verified: verifying a domain another organization holds fails with `DomainTaken` until that one's record is gone. A unique column holds it to one, even when several organizations verify the same domain at once, on several servers.
- The lookup goes through the `Dns` trait, the system's resolver by default through hickory-resolver, or your own with the provider's `.dns(..)`. Tests fake it with `laravel_organization::dns::fake()`, under [Testing](#testing).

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

- `cache()` and `storage()` fail with `NoCurrentOrganization` outside an organization.
- Paths go in and come out relative to the organization, and can't leave its directory, since the disk refuses `..`.
- Neither wraps every method of the framework's: `acme.cache().key("stats")` and `acme.storage().path("logo.png")` give the key and path for the rest.
- A purge deletes the organization's files on the default disk. Delete those on other disks in an `OrganizationPurged` listener, with `event.organization.storage().disk("s3").delete_directory("")`, and let cache entries expire.

**Its own key.** `encrypter()` is the framework's `Encrypter` with a key of the organization's, for what only it should read, as a column of letters or of medical notes. The key is made with the organization, so it commits or rolls back with its row, and a create that can't store it, as before `laravel migrate` made its table, leaves no organization; it's the same on every server, and a purge destroys it, so what it encrypted can't be read again, even from a copy of the rows:

```rust
let encrypter = acme.encrypter().await?;
let sealed = encrypter.encrypt_string("Dear parents, ..")?;   // keep it in a text column
let letter = encrypter.decrypt_string(&sealed)?;
```

- The keys are kept in the central `organization_keys` table, each encrypted with `APP_KEY`. Rotate `APP_KEY` with the old one in `APP_PREVIOUS_KEYS`, which decrypts the keys, keep it there, and keep `APP_CIPHER`: without them, every organization's key, and what it encrypted, is lost.
- `laravel_organization::encrypter()` is the current organization's, as `storage()` gives its files, and fails with `NoCurrentOrganization` outside one.
- An organization made before 0.4 gets its key the first time it's asked for, inside the transaction that asks, if any, so a transaction that rolls back takes the key with it, and what it encrypted and wrote outside, as a file, can't be read again: run `laravel organization:keys` once, which gives each one without a key its own, outside a transaction, before you encrypt with them in requests.
- Asking a copy of a purged organization for its key fails, saying it was purged, and a key that doesn't decrypt with `APP_KEY` fails saying to put the `APP_KEY` it was kept under in `APP_PREVIOUS_KEYS`.
- **Backups:** a backup taken before a purge still holds the purged organization's key, encrypted with `APP_KEY`, beside its rows. Its data is gone for good only once those backups have expired, so keep backups for no longer than you promise to keep a purged organization's data, and keep `APP_KEY` out of them.
- It's AES-256-GCM, and it encrypts what the application gives it: the package's own tables aren't encrypted with it, nor are the files on its disks but those `storage().encrypted()` writes.

**Encrypted files.** `storage().encrypted()` writes and reads an organization's files encrypted with its key, as the bytes they are, where the `Encrypter`'s strings would grow a PDF by about 2.4 times through base64 and JSON:

```rust
acme.storage().encrypted().put("letters/1.pdf", pdf).await?;          // on the default disk
let pdf = acme.storage().encrypted().get("letters/1.pdf").await?;
laravel_organization::storage()?.disk("s3").encrypted().put("photos/7.jpg", photo).await?;
```

- Each file has a key of its own, from the organization's and a random salt, and is AES-256-GCM in chunks of 64 KiB, so it grows by 39 bytes and 16 for each 64 KiB: a 20 MB PDF by 5 KB. `put` and `get` hold the whole file in memory, as `storage().put` does; the format has no limit of its own.
- A file decrypts only as it was written, at its path, for its organization: one changed by a byte, cut short, or copied to another path or another organization's directory fails, saying so. To move one, `get` it and `put` it again. A file `put` didn't encrypt fails too: read it with `storage().get`.
- The organization's key isn't rotated: rotating `APP_KEY` with the old one in `APP_PREVIOUS_KEYS` changes only what the key is kept under, so the files decrypt as before, and without it they fail as `encrypter()` does. A purge deletes the key with the files on the default disk, so a copy of one elsewhere can't be read again, but from a database backup that still holds the key.
- `export().with_files()` puts them in the zip decrypted, so its owner can read them, and fails on one that doesn't decrypt. The zip stays among the organization's files, in the clear, until a purge: delete it once it's downloaded, or write it [encrypted](#lifecycle), with `.encrypted()`, and send it with `download()`.

**Broadcasting.** Channels are under `organizations.{slug}`. `channel.organizations()` in `routes/channels.rs` lets the organization's members, and only them, subscribe to `organizations.{slug}` and `organizations.{slug}.{name}`; a trashed or suspended organization's channels refuse everyone:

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

**Logs.** While an organization is current, every log line carries `organization_id`, and `project_id` with a project, through `laravel::context`, so jobs dispatched there carry them too. The request's work, and `execute`'s, run in an `organization` span with both, so traces show them.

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

// The member's own account stays closed to the admin meanwhile
route.middleware((Authenticate, ProtectFromImpersonation)).group(|route| {
    route.put("/user/password", update_password);
});
```

- `impersonate` checks `OrganizationPolicy::impersonate` itself, so a route can't forget to: an admin, or the owner, may impersonate a member whose role is below theirs, never the owner, themselves, or someone outside the organization.
- The organization becomes the session's, and the only one the impersonation reaches: the member's other organizations, by header, path, `switch_to` or broadcast channel, refuse it with `CannotImpersonate`, and so does every request once the admin may no longer impersonate the member, as when they're demoted. One impersonation at a time: starting another fails with `AlreadyImpersonating`.
- Put `ProtectFromImpersonation` on the member's account routes, such as their password, email address, two-factor settings and API tokens: while an admin is signed in as them, those are a `403`, or the admin could take the account over.
- While it lasts, views get `impersonation`, and `laravel_organization::impersonation()` returns it: who the admin is, whom they're signed in as, and where. With the `inertia` feature, Inertia pages behind `IdentifyOrganization` get it as a shared prop with `impersonator_id`, `user_id` and `organization`, the organization's name, and nothing more.
- Put the banner in your layout with `{% include "organization::impersonation" %}`, or your own at `resources/views/vendor/organization/impersonation.html`.

**The audit log.** The `organization_audit` table keeps the organization's sensitive actions, `impersonation.started` and `impersonation.stopped`, `role.changed`, `ownership.transferred` and `member.removed`, each with the actor, the target, the time and the IP:

```rust
for entry in acme.audit().order_by(Audit::id).get().await? {
    println!("{} by {:?} on {:?} from {:?} at {}", entry.action, entry.actor_id, entry.target_id, entry.ip, entry.created_at);
}
```

- The actor is the user `IdentifyOrganization` signed in, or the impersonator for an impersonation. An action taken while impersonating names the admin in `details.impersonated_by`.
- The IP is the address of the request the action was taken in. A queued job doesn't carry it, so `jobs` and `failed_jobs` never keep a user's address: an action a job takes is recorded with the user who dispatched it as the actor and no IP.
- The audit log is in the central database, beside the organizations, and the export and the purge take its rows.

## Policies

`OrganizationPolicy` and `ProjectPolicy` check abilities by the default roles, in a project by the project's role:

```rust
user.authorize(OrganizationPolicy::invite, &acme).await?;
let may_edit = user.can(ProjectPolicy::update, &website).await?;
```

Members may `view`, admins may manage, and the owner may `delete` and `transfer_ownership`: [every ability](docs/api.md#policies). With roles of your own, write the policy with `has_role_in`, or with `has_permission_in` [by permission](#permissions):

```rust
#[policy]
impl InvoicePolicy {
    pub async fn update(user: &User, invoice: &Invoice) -> laravel::Result<bool> {
        match Organization::current() {   // the request's, read once by IdentifyOrganization
            Some(organization) if organization.id == invoice.organization_id => {
                user.has_role_in(&organization, Role::Admin).await
            }
            _ => Ok(false),
        }
    }
}
```

Roles and permissions don't look at whether the organization is trashed or suspended, so its owner may still be authorized to restore it. `IdentifyOrganization` refuses both; a policy handed an organization another way, by a route binding or in a job, checks `trashed()` and `suspended()` itself.

## Events

Every change dispatches an event, which you listen to, or fake in tests, as any of the framework's:

```rust
let events = event::fake().only::<MemberJoined>();
acme.add_member(&dana, Role::Member).await?;
events.assert_dispatched_where::<MemberJoined>(|event| event.user_id == dana.user_id());
```

- Organizations, projects, membership, the lifecycle, impersonation and domains each have theirs: [every event, its fields, and when it's dispatched](docs/api.md#events).
- `OrganizationCreated` and `ProjectCreated` follow `laravel::model::Created<..>`, so `event::fake()` records that instead; fake them with `event::fake().only::<OrganizationCreated>()`.

## Commands

The provider adds these, and schedules `purge` and `verify-domains` daily:

```shell
laravel organization:create "Acme" --owner dana@example.com [--slug acme] [--personal]
laravel organization:list [--trashed]
laravel organization:keys
laravel organization:purge
laravel organization:verify-domains
laravel organization:migrate [--organization acme] [--seed] [--parallel 4]
```

What each does: [`docs/api.md`](docs/api.md#commands).

## Configuration

Each setting comes from the environment, and is a field of the `OrganizationConfig` section, which `with_config` can change:

```rust
.with_config(|config, _| {
    config.section_mut::<OrganizationConfig>().resolvers = vec![Resolver::Header];
})
```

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
| `ORGANIZATION_REQUIRE_RLS` | as the provider says | `true` to refuse to start where row-level security can't hold, `false` to warn, as for `migrate` |

## Testing

Run code as an organization with `execute`, and requests with the header:

```rust
let invoices = acme.execute(|| Invoice::scoped().get()).await?;

app.get("/invoices").header("x-organization", "acme").acting_as(&user).await.assert_ok();
```

- `execute` takes a closure so the queries inside it are built once the organization is current.
- The session resolver needs the session: carry it to the next request with `with_cookies_from(&response)`, and keep `acting_as`, which doesn't write the session:

```rust
let switched = app.post("/organizations/globex/switch").acting_as(&user).await;
app.get("/dashboard").with_cookies_from(&switched).acting_as(&user).await.assert_see("Globex");
```

- Fake custom domains' lookups with `dns::fake()`, as `mail::fake()` fakes mail: it returns the fake, which answers only with the records the test publishes, for this application alone.

```rust
let dns = laravel_organization::dns::fake();
let mut domain = acme.domains().add("app.acme.com").await?;

dns.publish(domain.txt_record());
assert!(domain.verify().await?);
```

- Fake each disk a test reaches an organization's files on, as a purge, an upload or an export does, with `laravel::storage::fake("local")?` at the test's start. A test's organizations are numbered from 1, as the development database's are, so on the real disk their files would be the development organizations', and a test that reaches them fails, naming the fake, rather than read, zip or delete those:

```rust
let disk = laravel::storage::fake("local")?;
acme.storage().put("letters/1.pdf", pdf).await?;
acme.clone().purge().await?;
disk.assert_missing(&acme.storage().path("letters/1.pdf")).await;
```

- Fake events with [`event::fake()`](#events). A job dispatched on the `database` connection runs, through `InOrganization`, with `app.command("queue:work --stop-when-empty")`, and `app.job(..)` inside `acme.execute(..)` runs one attempt in Acme, on its database.
- The package's own tests run with `cargo test` on SQLite in memory; `cargo test --all-features` adds the Inertia props.

**Trying it out.** `examples/organization-demo` is a small JSON app: sign up with a personal organization, create an organization and a project, within a free plan of three members and one project, make an invitation link, accept it as a second user, switch organizations, and write and list notes, a scoped model whose text is unique in its organization. `tests/demo.rs` walks through it, and CI builds it.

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

### Testing with a database for each organization

With `refresh_database`, each test borrows a copy of the central database, as `app_test_3`. An organization it creates gets a database made from the copy's server and named after it, `app_test_3_organization7`, whatever `.database(..)` names, so tests at once never share one, and none reaches an organization's database outside the tests:

```rust
let acme = create!(Organization { name: "Acme", owner_id: owner.user_id() }).await?; // made and migrated
acme.execute(|| create!(Category { name: "Billing" })).await?;                       // rolls back with the test
app.get("http://acme.localhost/categories").acting_as(&owner).await.assert_ok();     // on its subdomain
```

- The test's `DATABASE_URL` needn't exist, as the framework makes its copies on the server without it. Give the tests a database of their own, as `app_test`, not the development one: the framework rebuilds any database named as one of its copies, `{database}_{n}`, which an organization's never is with the default names, but one that `.database(..)` names might be.
- The organization's row rolls back with the test, but its database, made and migrated outside the test's transaction, stays until the next test on the same copy starts, which drops it; a run leaves the last test's on each copy. An organization that a `seed_once` seeder made keeps its database for every test on the copy.
- The organization's connection runs in the test's transaction too, so what the test writes there rolls back. Its migrations, as `organization:migrate`'s, run on connections of their own: they don't see the test's rows, and a migration the test sets back through the organization's connection still counts as run for them. A statement on another connection that writes a row the test wrote waits for the test's transaction, which never ends, so keep the test's writes to an organization's tables in `execute` or in its requests.
- A request goes to an organization's subdomain of `ORGANIZATION_DOMAIN` with the whole URL, as `http://acme.localhost/categories` with `APP_URL=http://localhost`, or names it with the `X-Organization` header.

## Limits

What a package can't do on Laravel Rust 0.7.0, in short. Each one, the tests that pin it down, and the upstream hook that would lift it are in [`docs/scoping.md`](docs/scoping.md):

- **Model reads aren't scoped automatically:** `Invoice::all()`, `find`, `refresh` and plain route binding fail with `UnscopedQuery`. Use `scoped()`, `tenant_scope()` and `Scoped<M>`.
- **A queued job runs in its organization only with `InOrganization`** in its `middleware`, since a package can't act when a job starts, and its `failed` hook only inside `InOrganization::run(..)`, since the queue runs the hook outside the job's middleware; and it can't carry a scoped model, which the worker reloads by key alone: carry its key and read it with `scoped()`.
- **Hook-less inserts are refused** inside a tenant: use `create!([..])`, or `without_organization_scope`.
- **Raw SQL** must compare the tenant column, unqualified or qualified with the table's name; an alias, as `i.organization_id`, isn't recognized, and the query fails closed.
- **Row-level security** is set per request, job and `execute`, in a transaction, not per query, and code across organizations runs in `rls::bypass`.
- **An event a transaction holds inside `execute`** runs its listeners after `execute`'s work, outside its organization, and in the outer one when the transaction is an outer one: [run them at dispatch](#the-current-organization), with `listen_at_dispatch` or `#[event(at_dispatch)]`.
- **With a database for each organization**, code in an organization's request reaches the central tables with `central(|| ..)`, and an organization's table can't share its name with a central table the application queries, since the guard knows a query's table, not its model.
- **Files** are prefixed paths on the existing disks, not a custom disk.

## License

MIT
