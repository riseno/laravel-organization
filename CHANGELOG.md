# Changelog

## Unreleased

- Added the packages.atomesh.io page as the crate's homepage on crates.io.

## 0.1.0

- First release, for `laravel-rust` 0.3.0: organizations with projects, members with roles that projects inherit, email invitations and invitation links, and `IdentifyOrganization`, which makes a request's organization current from its domain, subdomain, path, header or session.
- Models marked `#[belongs_to_organization]` or `#[belongs_to_project]` read and write the current tenant's rows, and a query that forgets the scope, such as `Invoice::all()`, fails with `UnscopedQuery` instead of returning another organization's rows. Queued jobs run in their organization through `InOrganization`.
- Around them: tenant-aware validation rules, settings and feature flags, plans with seats and limits, suspension, purging and export, a scoped cache, files, broadcast channels and log context, impersonation with an audit log, custom domains verified by DNS, joining by email domain, PostgreSQL row-level security, and a database for each organization.
