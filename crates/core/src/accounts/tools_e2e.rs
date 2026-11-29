//! SPEC-0120 US-0369: the five users tools (IT-009, IT-012).

use super::testkit::Kit;
use crate::errors::code;
use crate::tools::users;

const LAST_ADMIN: &str = "The last active administrator cannot be disabled or demoted.";

async fn kit_with(admin: &str, user: &str) -> Kit {
    let kit = Kit::new(&[], None).await;
    let acc = kit.accounts();
    acc.create_user(admin, true).await.unwrap();
    acc.create_user(user, false).await.unwrap();
    kit
}

#[tokio::test]
async fn e2e_0120_it009_tools_mirror_the_screen() {
    let kit = kit_with("a@x.io", "u@x.io").await;
    let st = &kit.state;

    let made = users::create_user(st, "a@x.io", "New@X.io", false).await.unwrap();
    assert_eq!(made["email"], "new@x.io");
    assert_eq!(made["one_time_password"].as_str().unwrap().chars().count(), 20);

    let list = users::list_users(st, "a@x.io").await.unwrap();
    let rows = list["users"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let text = list.to_string();
    assert!(!text.contains("hash") && !text.contains("argon2") && !text.contains("one_time"));

    let e = users::list_users(st, "u@x.io").await.unwrap_err();
    assert_eq!(e.code, code::FORBIDDEN);

    users::set_user_admin(st, "a@x.io", "u@x.io", true).await.unwrap();
    users::list_users(st, "u@x.io").await.expect("promoted user is admin at once");
    users::set_user_admin(st, "a@x.io", "u@x.io", false).await.unwrap();
    let e = users::list_users(st, "u@x.io").await.unwrap_err();
    assert_eq!(e.code, code::FORBIDDEN);

    let r = users::reset_user_password(st, "a@x.io", "u@x.io").await.unwrap();
    assert_eq!(r["one_time_password"].as_str().unwrap().chars().count(), 20);
    let d = users::set_user_disabled(st, "a@x.io", "u@x.io", true).await.unwrap();
    assert_eq!(d["disabled"], true);
}

#[tokio::test]
async fn e2e_0120_it009_configured_admin_keeps_rights_when_disabled() {
    let kit = Kit::new(&["cfg@x.io"], None).await;
    let acc = kit.accounts();
    acc.create_user("cfg@x.io", false).await.unwrap();
    acc.create_user("a@x.io", true).await.unwrap();
    users::set_user_disabled(&kit.state, "a@x.io", "cfg@x.io", true).await.unwrap();
    users::list_users(&kit.state, "cfg@x.io").await.expect("auth.admins still admin");
    assert_eq!(kit.state.config.auth.admins, vec!["cfg@x.io".to_string()]);
}

#[tokio::test]
async fn e2e_0120_it012_tool_errors() {
    let kit = kit_with("a@x.io", "u@x.io").await;
    let st = &kit.state;
    let before = users::list_users(st, "a@x.io").await.unwrap();

    let e = users::create_user(st, "a@x.io", "a b", false).await.unwrap_err();
    assert_eq!(
        (e.code, e.message.as_str()),
        (code::INVALID_ARGUMENT, "Enter a valid email address.")
    );
    let e = users::create_user(st, "a@x.io", "U@X.IO", false).await.unwrap_err();
    assert_eq!(
        (e.code, e.message.as_str()),
        (code::NO_CLOBBER, "A user with this email already exists.")
    );
    let e = users::set_user_disabled(st, "a@x.io", "zz@x.io", true).await.unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (code::NOT_FOUND, "No such user."));
    let e = users::set_user_admin(st, "a@x.io", "a@x.io", false).await.unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (code::NO_CLOBBER, LAST_ADMIN));
    let e = users::reset_user_password(st, "a@x.io", "zz@x.io").await.unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (code::NOT_FOUND, "No such user."));
    let e = users::create_user(st, "u@x.io", "a b", false).await.unwrap_err();
    assert_eq!(e.code, code::FORBIDDEN);

    assert_eq!(users::list_users(st, "a@x.io").await.unwrap(), before);
}
