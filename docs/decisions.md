# Decisions, limits and what's next

Read this first; add to it last. The README is the user's guide, `docs/api.md` lists every public
item, and `docs/api-sketch.md` has each feature's API as drafted before its code. This file is
for whoever works on the package next.

Laravel-organization is a package for Laravel Rust 0.3.0 (`laravel-rust = "=0.3.0"`, pinned):
SaaS organizations, projects, members and roles, invitations, the current tenant, and models
scoped to it. Pass 1 (commits `e24cf86`, `f4e68e1`) built the core; pass 2 (`b1c301e` to the
commit that adds this file) added the eleven features below. The owner's rule for every API:
Laravel's vocabulary and Laravel Rust's idioms, few concepts, one-line defaults, a doc comment with
an example on every public item, and errors that say what to do next.

## Where things live

| Feature | Code | Tests |
| --- | --- | --- |
| Provider, config, the `Tenancy` service | `src/service_provider.rs`, `src/config.rs` | all |
| Organizations, projects, levels | `src/organization.rs`, `src/project.rs`, `src/tenant.rs` | `tenants.rs`, `levels.rs` |
| Members, roles, policies | `src/membership.rs`, `src/role.rs`, `src/policy.rs`, `src/user.rs` | `members.rs`, `policies.rs` |
| Invitations | `src/invitation.rs` | `invitations.rs`, `concurrency.rs` |
| Current tenant, `IdentifyOrganization`, `execute` | `src/current.rs`, `src/middleware.rs` | `current.rs`, `jobs.rs` |
| Scoped models and the guard | `src/scope.rs`, `src/hooks.rs`, `macros/` | `scoping.rs`, `limits.rs`, `inserts.rs` |
| Validation rules | `src/validation.rs` | `validation.rs` |
| Settings, feature flags | `src/settings.rs`, `HasFeatures` impls in `organization.rs`, `project.rs` | `settings.rs` |
| Plans | `src/plan.rs`, `check_seats` in `service_provider.rs`, `check_limit` in `project.rs` | `plans.rs` |
| Suspend, purge, export | `src/lifecycle.rs`, `organization:purge` in `src/console.rs` | `lifecycle.rs` |
| Cache, storage, broadcasting, log context | `src/cache.rs`, `src/storage.rs`, `src/broadcast.rs`, `src/current.rs` | `beyond.rs` |
| Impersonation, audit log | `src/impersonation.rs`, `src/audit.rs`, listeners in `service_provider.rs` | `impersonation.rs` |
| Custom domains | `src/domains.rs`, the `domain` resolver in `middleware.rs` | `domains.rs` |
| Joining by email domain | `src/auto_join.rs`, `join` in `src/user.rs` | `auto_join.rs` |
| Row-level security | `src/rls.rs` | `rls.rs` (PostgreSQL only) |
| A database for each organization | `src/isolation.rs`, `organization:migrate` | `databases.rs` |
| The example app | `examples/organization-demo` | `demo.rs` |

Migrations: `database/migrations` (always) and `database/projects` (with `ORGANIZATION_PROJECTS`).
Pass 2 added the `suspended_at` column, `organization_audit`, `organization_domains` (which took
over pass 1's `organizations.domain` column, its values kept as unverified domains) and the
auto-join columns.

## Decisions, and why

- **Scoping is a guard, not a scope.** `#[model]` gives a package no hook into the queries it
  starts, so `Invoice::all()` can't be scoped. A `before_executing` callback fails any select,
  update or delete of a scoped table whose condition lacks the tenant column (`UnscopedQuery`),
  and the typed API (`scoped()`, `tenant_scope()`, `Scoped<M>`, the hooks) does it right. Fail
  closed: no current tenant is `NoCurrentOrganization`, never every row.
- **Inserts without hooks are refused** inside a tenant (`UnscopedInsert`): the guard sees
  placeholders, not bound values, and `Model::insert` runs no hook, so nothing could fill in or
  check the tenant. An insert passes right after the model's `creating` hook (a one-shot flag in
  the context), inside `without_organization_scope`, or with no tenant current.
- **Validation** reuses the framework: `unique(.., filter = M::tenant_scope())` in attributes, and
  `Rule::unique_in_organization` / `exists_in_organization` (an extension trait on `Rule`, as the
  framework's `DatabaseRules` is) in `rules` functions. Attribute filters are rebuilt per request,
  so the tenant is current.
- **Settings** are a dot-path view of the `settings` JSON column (`HasSettings::settings()`, a
  trait because `#[model]` makes `Organization::settings` a column constant). `set` saves the
  whole document: concurrent sets of different keys can lose one (`ponytail:` note in the code).
- **Feature flags** use the framework's `HasFeatures` with `Organization|{id}` and `Project|{id}`
  scopes: no custom store was needed, since `ScopeKey` already keeps organizations apart.
- **Plans**: `Plan::new(name).seats(n).max(limit, n)`; a list of plans is a provider, picking by the
  `plan` setting, else the first; `allows` / `authorize` mirror a Gate. The package enforces seats
  (joins) and `projects` (create, restore). Limits are checked before the insert, so two creates
  at once can both take the last one (`ponytail:` note).
- **Suspension** is refused by `IdentifyOrganization` with the framework's `403` page, which shows
  the error's message: no view of our own, so it reads the same in MiniJinja and Inertia apps.
  Non-members get `NotAMember` first, so they don't learn of the suspension.
- **Purge** deletes scoped rows itself, project models first, retrying tables another table's
  foreign key holds up, each delete in a savepoint. Export serializes rows through their models,
  so `#[serde(skip)]` columns stay out. Feature-flag rows and files aren't purged (ids aren't
  reused; delete files in an `OrganizationPurged` listener).
- **Cache and storage scoping is explicit** (`acme.cache()`, `cache()?`, `acme.storage()`,
  `storage()?`), not a global switch: the package's own cache locks are taken from any tenant and
  must not split. Storage relies on the framework refusing `..` in paths.
- **Broadcast channels** are `organizations.{slug}[.{name}]`: a model formats as its route key, so
  an event with an `organization` field names the channel in its attribute. `channel.organizations()`
  registers both patterns with a membership check; the app owns `routing.channels(..)`, which can
  only be called once.
- **Impersonation** is an extension trait on the framework's `Auth<U>` (`auth.impersonate(&org,
  &member)`), which checks `OrganizationPolicy::impersonate` itself so a route can't forget to.
  Platform staff who aren't members can't impersonate; one impersonation at a time.
- **Audit** entries come from listeners on the package's events; the actor and IP come from hidden
  context that `IdentifyOrganization` and the `web`-group middleware set. An action while
  impersonating records `details.impersonated_by`.
- **Custom domains** are verified by a TXT record `_laravel-organization.{domain}` through a `Dns`
  trait (`SystemDns` = hickory-resolver, `FakeDns` for tests). Several organizations may add a
  domain, so a squatter can't block its owner; only one may have it verified (`DomainTaken`). The
  daily check unverifies a domain whose record is gone and leaves it alone when the lookup fails.
- **Auto-join needs a verified domain**, or any organization could claim `gmail.com`. The user's
  address must be verified too (`HasOrganizations::email_verified`, the `email_verified_at`
  column). `at_signup` listens to `Created<User>` and `Updated<User>` of `email_verified_at`.
- **Row-level security** runs the whole request in a transaction with
  `set_config('laravel_organization.organization_id', id, true)`, since no hook runs SQL on
  checkout. The policy lets every row through when no tenant is set, so commands, jobs and the
  purge keep working; it guards requests. It's opt-in (`.row_level_security()`), a no-op off
  PostgreSQL.
- **A database for each organization** switches the default connection (`using_connection`) for
  requests and `execute`, registering `organization_{id}` at runtime. The package's own tables
  (organizations, projects, memberships, invitations, domains, audit) stay central and its queries
  go there through `central(|| ..)`. Projects stay central because a model remembers the
  connection it was read from and its relations follow it, so `create!(acme.projects() { .. })`
  would go central anyway. `Domain` and `Audit` are plain models, central, for the same reason
  and because the domain resolver reads them before any tenant is current. `central` and
  `execute` take closures: a builder resolves its connection when it's built, not when awaited.
  Tenant migrations run on their own connection, outside any open transaction, since MySQL's DDL
  commits.

## Limits, and the tests that pin them

| Limit | Pinned by |
| --- | --- |
| `Invoice::all()`, `find`, plain route binding, `refresh()`/`fresh()`/`update_values()` fail on a scoped model | `scoping.rs::no_public_path_reaches_another_organizations_rows`, `limits.rs::a_scoped_models_reloads_by_key_fail_as_the_readme_says` |
| A hand-written `filter(organization_id.eq(other))` passes: the guard reads SQL, not values | `scoping.rs` |
| Raw SQL must compare the tenant column, unqualified or with the table's name; an alias fails closed | `limits.rs::raw_sql_of_a_scoped_table_needs_the_tenant_column_too` |
| Queued jobs must carry keys, not scoped models (the worker reloads by key) | `jobs.rs` |
| Upserts of scoped tables need `without_organization_scope` | `limits.rs::upsert_of_a_scoped_table_needs_the_opt_out` |
| `Model::insert` inside a tenant is refused | `inserts.rs` |
| A plain `unique`/`exists` of a scoped table fails; `ignore = route(..)` binds unscoped and fails | `validation.rs::a_plain_rule_names_the_fix`, `scoping.rs::validation_rules_that_read_a_scoped_table_are_refused` |
| RLS guards requests only, and needs a non-superuser role to apply | `rls.rs` |
| With a database each, code in a tenant reaches central tables only through `central` | `databases.rs::the_packages_own_tables_stay_central` |

## Upstream hooks that would remove them

1. **`Scopes` trait applied in `model::__query::<M>()`** (`#[model(scopes)]`, with
   `Builder::without_scopes()`): scoping by default, like Eloquent's global scopes; the guard
   would stay as a check.
2. **`Hooks::inserting(rows: &mut [Values])`** called by `Model::insert` and `upsert`: fill in the
   tenant instead of refusing.
3. **A pool checkout/checkin hook**, `db::manager().on_checkout(|connection| async { .. })`, or
   session settings applied from the context: RLS per query, without a request transaction.
4. **A model connection resolver** consulted by `__query` when `META.connection` is `None`, as
   `db::manager().route(|model: &ModelMeta| Option<String>)`: per-tenant databases without
   switching the default, so no `central(..)`.
5. **A custom storage disk driver**: a real tenant-prefixed disk instead of the wrapper.

## Running the tests

Builds go to the T9 drive on the owner's Mac; use `-j4` there, as memory is short:

```shell
export CARGO_TARGET_DIR=/Volumes/T9/tmp/laravel-organization-target TMPDIR=/Volumes/T9/tmp CARGO_PROFILE_DEV_DEBUG=0
cargo fmt --all --check
cargo clippy -j4 --workspace --all-targets -- -D warnings
cargo clippy -j4 --workspace --all-targets --all-features -- -D warnings
cargo test -j4 --workspace                    # SQLite in memory
cargo test -j4 --workspace --all-features     # adds the Inertia props
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --features inertia,laravel/database-sqlite
```

The database matrix, as CI's `databases` job runs it (`.github/workflows/ci.yml`), against a server
whose user may create databases (each test borrows a numbered copy, and `databases.rs` creates
`organization_test_*` databases):

```shell
docker run -d --name lo-pg -e POSTGRES_PASSWORD=password -e POSTGRES_DB=organization -p 55432:5432 postgres:16-alpine
TEST_DATABASE_URL=postgres://postgres:password@127.0.0.1:55432/organization cargo test -j4 --features laravel/database-postgres --lib --tests
docker run -d --name lo-mysql -e MYSQL_ROOT_PASSWORD=password -e MYSQL_DATABASE=organization -p 33306:3306 mysql:8.4
TEST_DATABASE_URL=mysql://root:password@127.0.0.1:33306/organization cargo test -j4 --features laravel/database-mysql --lib --tests
```

`rls.rs` asserts only on PostgreSQL, as the role `laravel_organization_rls`, since the test user
is a superuser, whom row-level security never applies to. Nothing in the suite uses the network:
DNS goes through `common::DNS`, a `FakeDns`.

## What's next

- Propose the five hooks above upstream; each one removes a workaround here.
- `DatabasePerOrganization`: per-organization queue, cache and session stores point at the central
  connection by hand today; a typed source (not a URL) isn't supported; jobs run on the central
  database unless they `execute`.
- Row-level security for jobs and commands (they don't set the tenant), and a policy for
  `organization_domains`, which the domain check must read across organizations.
- Plans: a lock around project creation to make the limit exact under concurrency.
- Release: nothing is tagged or published; `publish = false` in `Cargo.toml`.
