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
  delete whichever row they conflict with, are refused outside `without_organization_scope`.
- **Each driver's SQL, and SQL written by hand**, read alike: the guard ignores case, quoting and
  spacing. On MySQL, which has no `returning`, `create!` reads the new row back by its key, which
  the guard allows only as the statement right after the insert succeeded, from the same call.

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
- The `unique` and `exists` validation rules need the tenant scope as their filter, or
  `Rule::unique_in_organization`. A `unique` rule's `ignore = route(..)` binds the row unscoped
  and fails: ignore the row by its key instead.

## Row-level security

`rls::enable` enables and forces row-level security on the table. With `row_level_security()`,
the first statement of each request's transaction sets `laravel_organization.organization_id`
with `set_config(.., true)`, the same as `SET LOCAL`, so the policy sees it until the request ends.
Each attempt of a job with `InOrganization`, and `execute`'s work, run in such a transaction too,
which rolls back when they fail; an `execute` inside a request or another `execute` is a savepoint
that puts the outer organization back when it ends.

- The policy lets every row through when no organization is set, so other commands and jobs,
  migrations and the purge work as before: it guards requests, jobs with `InOrganization` and
  `execute`, and the guard stays the first line everywhere.
- A request, job or `execute` holds its connection until it's done, a task it spawns with
  `laravel::task::spawn` can't query, as in any transaction, and a statement that fails ends the
  transaction for the rest of it. Inside a request, run `execute`s one at a time: two at once, as
  `join!` runs them, are two savepoints of one transaction, and fail.
- Forcing the policy applies it to the table's owner, usually the application's role, but
  superusers and roles with `BYPASSRLS` still see every row.
- Leave it off `organization_domains`: verifying a domain checks every organization's.

## Upstream hooks

What a package can't do on Laravel Rust 0.3.0, and the hook in `laravel-rust-database` that would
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
- **A custom storage disk.** The framework has no custom-disk hook, so `storage()` prefixes paths
  on the existing disks.
- **Acting when a job starts.** A `queue::before(|job| ..)` hook, as Laravel's `Queue::before`,
  would let the package reload every job's organization, with no `InOrganization` to list.
