//! A small SaaS on laravel-organization, as the README's "Trying it out" runs it: sign up with a
//! personal organization, create an organization and a project, invite by link, accept as a
//! second user, switch organizations, and list notes, a model scoped to the current one.
//!
//! It answers JSON, keeps its data in `organization-demo.sqlite`, and `tests/demo.rs` walks
//! through it.

mod app;

use std::process::ExitCode;

fn main() -> ExitCode {
    app::configure().run()
}
