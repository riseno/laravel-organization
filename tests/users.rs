//! A user model keyed by the `u64` that `laravel new` generates works as an `i64` one does.

mod common;

use laravel::model::{create, model};
use laravel_organization::prelude::*;

/// The users table, keyed as `laravel new` keys it.
#[model(table = "users")]
pub struct NewUser {
    pub id: u64,
    pub name: String,
    pub email: String,
    pub password: String,
}

impl HasOrganizations for NewUser {}

#[laravel::test(app = common::create)]
async fn a_user_keyed_by_u64_is_a_member_as_one_keyed_by_i64_is() {
    let taylor = create!(NewUser {
        name: "Taylor",
        email: "taylor@example.com",
        password: "password",
    })
    .await
    .unwrap();
    let dana = create!(NewUser {
        name: "Dana",
        email: "dana@example.com",
        password: "password",
    })
    .await
    .unwrap();
    let acme = create!(Organization {
        name: "Acme",
        owner_id: taylor.user_id(),
    })
    .await
    .unwrap();

    acme.add_member(&dana, Role::Admin).await.unwrap();

    assert!(taylor.owns(&acme));
    assert_eq!(dana.role_in(&acme).await.unwrap(), Some(Role::Admin));
    let names: Vec<_> = dana
        .organizations()
        .await
        .unwrap()
        .into_iter()
        .map(|organization| organization.name)
        .collect();
    assert_eq!(names, ["Acme"]);
    let members = acme.members().with_users::<NewUser>().await.unwrap();
    let members: Vec<_> = members
        .iter()
        .map(|member| (member.user.name.as_str(), member.role))
        .collect();
    assert_eq!(members, [("Taylor", Role::Owner), ("Dana", Role::Admin)]);
}
