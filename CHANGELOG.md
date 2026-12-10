# Changelog

## Unreleased

- Added the packages.atomesh.io page as the crate's homepage on crates.io.
- `settings_mut().set(..)` and `.forget(..)` change the settings as the database has them, with the row locked, in a transaction, so two requests that set different keys at once, on any servers, keep both. The model is then the row as saved.
- With `row_level_security()`, each attempt of a job with `InOrganization`, and `Organization::execute` and `Project::execute`'s work, run in a transaction that sets the organization for PostgreSQL's policies, as requests do. A failed one rolls back, and an `execute` inside another, or inside a request, puts the outer organization back when it ends.
- `InOrganization.delete_when_missing()` deletes a job whose organization or project is trashed or deleted, as Laravel's `$deleteWhenMissingModels` does, and `InOrganization.release_when_suspended(delay)` puts one back on the queue while its organization is suspended. Failing for good stays the default.
- `purge()` also deletes the organization's files on the default disk, and its and its projects' feature flag values in the `database` store.
- Deleting a user trashes the organizations they own, their personal one too, as Jetstream's `DeleteUser` deletes their teams, with an `OrganizationTrashed` event each. Their memberships of other organizations are removed, as before.
- Permissions per role, as Jetstream's: `OrganizationServiceProvider::permissions(role, [..])` lists what members with a role may do, as `invoices:update`, with `*` for any one part and, last, for the rest (`invoices:*`, `*:create`, `*`). `user.has_permission_in(&tenant, "invoices:update")` checks it by the user's role there, a project's override or inherited role too, so a policy can ask for a permission, and `user.permissions_in(&tenant)` lists them. The owner has every permission; without a list, no other role has any.
- `RequireRole(Role::Admin)` and `RequirePermission("invoices:update")`, route middleware as spatie's `role:` and `permission:`, go after `IdentifyOrganization` and refuse a member without the role, or a higher one, or the permission, in the current project, else the organization, with a `403` that names it (`MissingRole`, `MissingPermission`).
- A plan's `projects` limit holds when servers create or restore projects at once. Each project not trashed takes a place in the plan, in the new `projects.plan_slot` column, which a unique index keeps to one project per place in an organization, so the database refuses a project past the limit: a create that loses the race for the last place fails with the database's unique violation, and with `PlanLimitReached` when tried again; a restore looks again itself. Trashing a project, with `trash()` or `update!`, frees its place, and bringing one back with `update!` checks the plan as `restore()` does.

### Upgrading

- **Run `migrate`.** It adds the `projects.plan_slot` column and its unique index. Projects from before get no place, and count toward the limit all the same.
- **Purging deletes files and flag values.** `purge()` and the daily `organization:purge` now delete `organizations/{id}/` on the default disk, and the organization's and its projects' rows in the `database` feature store's table. An `OrganizationPurged` listener that deleted those files can go; keep one for files on other disks.
- **Deleting a user trashes what they own.** Before, it removed only their memberships, and their organizations were left with an `owner_id` that named nobody. Now each organization they own is trashed and purged after `ORGANIZATION_PURGE_AFTER_DAYS`, unless it's restored first. Move ownership with `transfer_ownership` before deleting a user whose organizations should stay.
- **Row-level security covers jobs and `execute`.** With `row_level_security()` on PostgreSQL, a job with `InOrganization` and `execute`'s work now hold a connection in a transaction while they run, roll back when they fail, and see only their organization's rows in the tables `rls::enable` secured, as requests do.

## 0.1.0

- First release, for `laravel-rust` 0.3.0: organizations with projects, members with roles that projects inherit, email invitations and invitation links, and `IdentifyOrganization`, which makes a request's organization current from its domain, subdomain, path, header or session.
- Models marked `#[belongs_to_organization]` or `#[belongs_to_project]` read and write the current tenant's rows, and a query that forgets the scope, such as `Invoice::all()`, fails with `UnscopedQuery` instead of returning another organization's rows. Queued jobs run in their organization through `InOrganization`.
- Around them: tenant-aware validation rules, settings and feature flags, plans with seats and limits, suspension, purging and export, a scoped cache, files, broadcast channels and log context, impersonation with an audit log, custom domains verified by DNS, joining by email domain, PostgreSQL row-level security, and a database for each organization.
