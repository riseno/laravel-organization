# How the scope is enforced

Laravel Rust's `#[model]` generates `Invoice::all()`, `find()`, `query()`, route binding and the
queue's model reloads, and gives a package no hook into the queries they start: there are hooks
for single-model writes, and none for reads. So the scope can't be added to `Invoice::all()`.
Instead, the package has two parts:

1. **A typed API**: `scoped()`, `tenant_scope()`, `Scoped<M>`, and hooks that fill in and check
   the tenant on every model write.
2. **A guard** that makes forgetting the scope an error.

## The guard

The provider registers a `before_executing` callback on every connection, and
`#[belongs_to_organization]` registers the model's table with it.

- **Reads, updates and deletes**: before one of a scoped table runs, the guard checks that its
  condition compares the tenant column with a value, a list or a subquery. One that doesn't fails
  with `UnscopedQuery`, naming the model and the fix, so `Invoice::all()`, `Invoice::find(id)`,
  `dana.invoices().get()`, a bulk `update!` and plain route binding fail rather than return or
  change another organization's rows.
- **Unions and joins**: each query of a union needs the scope, and comparing the tenant column
  with another column, as a join's condition `invoices.organization_id = organizations.id` does,
  isn't the scope.
- **A model's own update or delete** names only its key, so the guard lets it through only as the
  statement right after the model's hooks checked its tenant: the model's, and that the row with
  its key is the current organization's, read in the database, so a model built by hand can't
  name another's row. An update that sets the tenant column is refused.
- **What the hooks checked is for that one statement.** The task's next statement uses it up,
  whatever it is, so a write that fails or is dropped before its statement leaves nothing for a
  later `find`, update or delete. Each task has its own: one spawned with `laravel::task::spawn`,
  which shares the context, can't use another's.
- **No current organization**: `scoped()` compares the column with `NULL`, which matches no row,
  and the guard turns that into `NoCurrentOrganization`.
- **Inserts** pass as the statement right after the model's `creating` hook filled in and checked
  their tenant, as `create!`'s do; one that ran no hook is refused inside a tenant with
  `UnscopedInsert`.
- **Upserts**, `insert_or_ignore` and `REPLACE` of a scoped table, which skip, overwrite or
  delete whichever row they conflict with, are refused outside `without_organization_scope`, and
  so is a `MERGE` that names one.
- **Each driver's SQL, and SQL written by hand**, read alike: the guard ignores case, the table's
  name's too, quoting, spacing, as in `select*from invoices` or `(..)union(..)`, and comments, read
  as the database reads them, so neither a comment before a table's name, as `from /* all */
  invoices`, nor a condition commented out, as `-- where organization_id = ?`, gets an unscoped
  read through, while a `--` inside a string is part of it. MySQL's `/*! .. */` is read as the SQL
  it runs. On MySQL, which has no `returning`, `create!` reads the new row back by its key, which
  the guard allows only as the statement right after the insert succeeded, from the same call.
- **Where a statement names a table**: after `from`, `join`, `update`, `into`, `using` or `table`,
  with its schema or not, in parentheses or not, and in a list of tables after a comma, as `from
  users, invoices` or MySQL's `update users, invoices`, but not as a column, as
  `suggestions.invoices`, `set invoices = ?` or a select's `invoices`, nor as an alias: a column
  named after a scoped table doesn't make a query of the table. What an `insert_using` reads, its
  `select` or `table`, needs the scope as any select does, and so does each query of a union,
  `intersect` or `except`.

## Each organization's tables

With `DatabasePerOrganization` each organization's database holds its rows alone, so the guard
above is off, and another `before_executing` callback takes its place: it fails a statement of an
organization table that runs off the current organization's database.

- **Which tables**: those of models with `#[in_organization_database]` above `#[model]`, and the
  scoped models', `#[belongs_to_organization]` and `#[belongs_to_project]`. `Project`'s, which is
  central, isn't one.
- **Where**: outside any organization, a statement of one on the central connection fails with
  `NoCurrentOrganization`, or `JobNotInOrganization` in a job dispatched inside one, where the
  central database's table of the same name would answer. Inside an organization, one on any
  connection but its own fails with `NotInOrganizationDatabase { table }`: the central one, inside
  `central`, or another organization's, which a model read there writes to.
- **What gets through**: a connection made with `db::manager().connect(..)`, which the framework
  names `on-demand`, as a new organization's migrations run on, from another organization's
  request too; another connection outside any organization, as
  `using_connection("organization_7", ..)`, which names its database; `without_organization_scope`,
  as the export's read of the central database's scoped tables; and statements other than reads
  and writes, such as `create table`.
- **How it reads a statement**: as the scope's guard does, ignoring case, quoting and spacing, and
  finding a table where the scope's guard does: after `from`, `join`, `into`, `update` or
  `using`, with its schema or not, and in a list of tables after a comma, but not as another
  table's column, as `teams.members` or `set members = ?` are.
- **Its cost**: nothing with `SharedDatabase`, where it isn't registered. With a database for each
  organization, a scan of each statement for the organization tables' names, and the current
  organization's connection for the statements that name one.

## Limits

`tests/scoping.rs` and `tests/limits.rs` pin these down:

- The guard reads the SQL, not the bound values: a hand-written
  `filter(Invoice::organization_id.eq(other))` is an explicit choice it lets through, as are
  `without_organization_scope`, the tenant scope OR'ed with another condition,
  `filter(Invoice::tenant_scope() | Invoice::public.eq(true))`, and a tenant column `is_in` a
  subquery of every organization.
- A model's own update or delete reads the row by its key first, one query more, to check that
  it's the current tenant's; with a database for each organization it doesn't, since every row
  there is.
- `invoice.refresh()`, `fresh()` and `update_values()` read by key alone, like `find`, so they fail
  on a scoped model: read it again with `Invoice::scoped().find(id)`.
- A queued job that carries a scoped model fails, because the worker reloads it by key alone.
  Carry its key and read it with `scoped()`, which works once the job runs in its organization.
- A job runs in the organization it was dispatched in only through `InOrganization` in its
  `middleware`: the framework gives a package no hook when a job starts, so the package can't
  reload the organization for every job. Its payload carries the organization's and project's
  keys, and a job without the middleware runs in none, failing closed with `JobNotInOrganization`.
  Its `failed` hook, which the queue runs outside its middleware, runs in the organization only
  inside `InOrganization::run(..)`.
- An event dispatched inside `execute` in a transaction, row-level security's or the work's own,
  waits for the commit, which runs its listeners after `execute`'s work, outside its organization:
  a queued listener's job is made then, and carries no organization, or the outer one when the
  transaction is an outer one, as a request's around `globex.execute(..)`. A listener run at
  dispatch, with `listen_at_dispatch` or `#[event(at_dispatch)]`, runs inside `execute`, and its
  job is still pushed at the commit. `tests/jobs.rs` pins both.
- `insert` runs no hooks, and the guard sees its placeholders, not the values they bind, so it
  can't fill in or check the tenant: inside a tenant, it's refused rather than trusted.
- A model with hooks of its own calls the package's last, with nothing awaited after them: what
  they check is for the task's next statement, so a query of the model's own after them uses it
  up, and the write fails with `UnscopedQuery` or `UnscopedInsert`.
- A create that fails after its hooks but before its insert, as one that leaves out a required
  column does, leaves what they checked to the task's next statement. On MySQL, whose creates
  insert without `returning`, that statement gets through if it's an `insert` of the same table.
- Raw `db::query!` and `db::table` reads, updates and deletes of a scoped table must compare its
  tenant column too, unqualified or qualified with the table's name. A column qualified with an
  alias, as `i.organization_id`, isn't recognized, and the query fails closed.
- The guard reads `select`, `with`, `table`, `values`, `insert`, `replace`, `update`, `delete` and
  `merge` statements. Others, as `explain analyze delete from invoices`, `copy`, `call` or a `do`
  block, pass unread: keep them to migrations, or inside `without_organization_scope` on purpose.
- A write inside a `WITH`, as `with recent as (..) update invoices set ..`, is read as the select
  its first word says: its condition, its `set` too, needs the tenant column, but a `set` that
  moves rows to another organization isn't refused there, as it is in a plain `update`. Keep such
  writes plain, or inside `without_organization_scope` on purpose.
- The `unique` and `exists` validation rules need the tenant scope as their filter, or
  `Rule::unique_in_organization`. A `unique` rule's `ignore = route(..)` binds the row unscoped
  and fails: ignore the row by its key instead.
- With a database for each organization, the guard knows a statement's table, not the model that
  built it, so an organization's table can't share its name with a central table the application
  still queries, as stancl/tenancy's tenant `users` beside a central `users` would: with the user
  model's, one of the package's, or one of the framework's database stores that the application
  uses, as the database queue's `jobs`, the application doesn't start, and with another, the
  central model's queries fail too. Rename one of the two.

## Row-level security

`rls::enable` enables and forces row-level security on the table. With `row_level_security()`,
the first statement of each request's transaction sets `laravel_organization.organization_id`
with `set_config(.., true)`, the same as `SET LOCAL`, so the policy sees it until the request ends.
Each attempt of a job with `InOrganization`, and `execute`'s work, run in such a transaction too,
which rolls back when they fail; an `execute` inside a request or another `execute` is a savepoint
that puts the outer organization back when it ends. A request's rolls back when it ends in an
error, which `Response::error()` tells from a response the handler returned, whatever its status,
which commits; one that called `rls::commit_even_on_error()` commits either way, as one that
looked up a code does, so the lookup's count stands with a `database` cache store.

- The policy lets no row through when no organization is set, and none in: the function it
  calls, `laravel_organization_id(table)`, which `rls::enable` creates, fails the statement with a
  message that names the table and where to run it, so a read doesn't come back empty as if the
  organization had no rows. A command, a job without `InOrganization`, a request outside
  `IdentifyOrganization`, a seeder or a data migration that reads or writes a protected table
  runs inside `rls::bypass`, or as one organization inside `execute`. A table without rows never
  calls it, so a query of an empty table may come back empty all the same. The purge and the export set
  their organization themselves. `rls::bypass` runs its work in a transaction, or a savepoint of
  the one it's in, as a migration's, that turns `laravel_organization.bypass` on, which the policy
  lets every row through for, and turns the guard off as `without_organization_scope` does; an
  `execute` inside it turns it off again for its own work. Migrations' DDL isn't held by the
  policy, so `migrate` itself needs no bypass.
- A write that must stand though the request fails, as a sign-in link claimed so it works once,
  a replay row or a lockout counter, calls `rls::commit_even_on_error()` once it's done. The
  request's transaction then commits whatever it ends in, with every write in it, before the
  call and after, on its one connection and in its organization, whose policy held each write.
  A panic still rolls it back, and so does a failed `execute` or `db::transaction` inside it,
  for what that wrote. A statement that fails aborts the transaction, which then can't commit,
  so run one that may, as an insert into a unique index, in a `db::transaction`. It does
  nothing in a job or an `execute` of their own, which commit when their work returns `Ok`.

  ```rust
  // POST /login: a wrong password is a `422` that keeps the attempt counted
  create!(LoginAttempt { email: email.clone() }).await?;
  rls::commit_even_on_error();
  auth.attempt(&email, &password).await?;
  ```

- The guard stays the first line everywhere: the policy is behind it, for a query the guard lets
  through, as one inside `without_organization_scope`.
- A request, job or `execute` holds its connection until it's done, a task it spawns with
  `laravel::task::spawn` can't query, as in any transaction, and a statement that fails ends the
  transaction for the rest of it. Inside a request, run `execute`s one at a time: two at once, as
  `join!` runs them, are two savepoints of one transaction, and fail.
- Forcing the policy applies it to the table's owner, usually the application's role, but
  superusers and roles with `BYPASSRLS` still see every row, so the application's role is neither.
  A server that starts with `row_level_security()` logs a warning when its role is one, and when a
  table's policy is still the one from before 0.4, which lets every row through with no
  organization set, or a table's policy doesn't apply to its role, as row-level security is off for
  the table or not forced on a table the role owns, or a scoped model's table in the database has
  no policy, `projects` aside, as `rls::enable` never ran for it. With
  `require_row_level_security()`, or `ORGANIZATION_REQUIRE_RLS=true`, it doesn't start instead,
  naming each table, nor when it can't run the check, and `ORGANIZATION_REQUIRE_RLS=false` lets a
  command that runs as the owner, as `migrate`, start.
- The two settings are ordinary ones, which any SQL on the connection may change: the policy keeps
  the application's own queries to their organization, but SQL an attacker injects can turn
  `laravel_organization.bypass` on as well as it can name another organization.
- The package's own tables take no policy: the middleware reads `projects` and
  `organization_domains` before it sets the organization, and verifying a domain checks every
  organization's.

## Upstream hooks

What a package can't do on Laravel Rust 0.5.0, and the hook in `laravel-rust-database` that would
let it:

- **Scoping every model query.** Have `model::__query::<M>()`, which every model query starts from
  (`query()`, `all()`, `find()`, relations, route binding, the queue's reload), apply a scope trait
  that `#[model]` implements as a no-op, the way it implements `Hooks`:
  `trait Scopes { fn scope(query: Builder<Self>) -> Builder<Self> { query } }`, opted into with
  `#[model(scopes)]`, with `Builder::without_scopes()` to opt out. `#[belongs_to_organization]`
  would implement it, `Invoice::all()` would be scoped like Eloquent's global scopes, and the guard
  could stay as a check rather than the enforcement.
- **Filling in an insert's tenant.** A `Hooks::inserting(rows: &mut [Values])` that `Model::insert`
  and `upsert` call would let the package fill in the tenant there too, instead of refusing them
  inside a tenant.
- **Row-level security per query.** The framework runs SQL on a pooled connection only when it
  opens one (`init_sql`), and `before_executing` is synchronous, so a package can't set the tenant
  on the connection a query checks out; a transaction is the one place it can pin one. A checkout
  hook, `db::manager().on_checkout(|connection| async { .. })` with a matching `on_checkin`, or
  session variables the pool applies from the context, as
  `Connection::session_settings(|| vec![("laravel_organization.organization_id", id)])` with `SET`
  on checkout and `RESET` on return, would let each query run with its tenant, without a
  transaction around the request.
- **Keeping a model on the central database.** `#[model(connection = "..")]` is a constant, and
  `using_connection` moves every model, so with a database for each organization, code in an
  organization's request reaches the central tables with `central(|| ..)`. A connection resolver
  that `__query` consults, `db::manager().route(|model: &ModelMeta| Option<String>)`, would keep
  them there.
- **Telling a model's statements from its table's.** `QueryInfo` names the connection and the
  SQL, not the model. A `model: Option<&'static str>` on it, from the builder of a model's query,
  which `__query::<M>()` starts with `M::META.name` at hand, would let the organization tables'
  guard check by model, so an organization's `Member` and the central `User` could both keep
  `users`.
- **A custom storage disk.** The framework has no custom-disk hook, so `storage()` prefixes paths
  on the existing disks.
- **Acting when a job starts.** A `queue::before(|job| ..)` hook, as Laravel's `Queue::before`,
  would let the package reload every job's organization, with no `InOrganization` to list, and
  one around a job's `failed` hook would run it there, with no `InOrganization::run`.
- **Making a held event's queued listeners' jobs at dispatch.** `queue::dispatch` makes a job
  with the context's values when it's called and pushes it at the commit; a held event's queued
  listeners could do the same, or after-commit work could keep the values it was registered
  with. Either would let listeners of an event dispatched inside `execute` run in its
  organization without `listen_at_dispatch`.
- **Resolving an Inertia page's props inside a route's middleware.** Inertia's middleware, in the
  `web` group, resolves a page's lazy props once the route's middleware is done, and the render
  that does it is private to `inertia-laravel-rust`, so they run off the organization's database
  and outside row-level security's transaction, though `Organization::current()` still names it.
  A public `render(response)`, or a hook around a prop's resolution, would let
  `IdentifyOrganization` resolve them in the organization, with no `execute` in the prop.
