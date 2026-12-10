use laravel::model::update;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::{Error, Organization, Project, central};

/// An organization's or a project's own settings, kept in its `settings` JSON column and read by
/// dot path. The prelude imports it:
///
/// ```no_run
/// use laravel_organization::prelude::*;
///
/// # async fn example(mut acme: Organization) -> laravel::Result<()> {
/// acme.settings_mut().set("billing.currency", "EUR").await?;
/// let currency: Option<String> = acme.settings().get("billing.currency")?;
/// # Ok(()) }
/// ```
///
/// Reading borrows the model as `&self`; [`set`](SettingsMut::set) and
/// [`forget`](SettingsMut::forget), which save it, borrow it mutably.
pub trait HasSettings {
    /// The settings, to read.
    ///
    /// ```no_run
    /// use laravel_organization::prelude::*;
    ///
    /// # fn example(website: &Project) -> laravel::Result<()> {
    /// let theme: Option<String> = website.settings().get("theme")?;
    /// # Ok(()) }
    /// ```
    fn settings(&self) -> Settings<'_>;

    /// The settings, to change and save.
    ///
    /// ```no_run
    /// use laravel_organization::prelude::*;
    ///
    /// # async fn example(mut website: Project) -> laravel::Result<()> {
    /// website.settings_mut().set("theme", "dark").await?;
    /// # Ok(()) }
    /// ```
    fn settings_mut(&mut self) -> SettingsMut<'_>;
}

impl HasSettings for Organization {
    fn settings(&self) -> Settings<'_> {
        Settings(&self.settings)
    }

    fn settings_mut(&mut self) -> SettingsMut<'_> {
        SettingsMut(Owner::Organization(self))
    }
}

impl HasSettings for Project {
    fn settings(&self) -> Settings<'_> {
        Settings(&self.settings)
    }

    fn settings_mut(&mut self) -> SettingsMut<'_> {
        SettingsMut(Owner::Project(self))
    }
}

/// The settings of one organization or project, to read, which [`HasSettings::settings`]
/// returns. A key names a path through nested objects with dots, as `billing.currency` names
/// `{"billing": {"currency": ..}}`, and a value reads as any type it decodes into, a struct of
/// your own too:
///
/// ```no_run
/// use laravel_organization::prelude::*;
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Default, Deserialize, Serialize)]
/// struct Billing {
///     currency: String,
///     seats: u32,
/// }
///
/// # async fn example(mut acme: Organization) -> laravel::Result<()> {
/// acme.settings_mut().set("billing", Billing { currency: "EUR".into(), seats: 5 }).await?;
/// let billing: Billing = acme.settings().get("billing")?.unwrap_or_default();
/// let seats: u32 = acme.settings().get_or("billing.seats", 1)?;
/// # Ok(()) }
/// ```
#[must_use = "settings do nothing until you read them"]
pub struct Settings<'a>(&'a Value);

impl Settings<'_> {
    /// The value at `key`, as `T`, or `None` when there's none.
    ///
    /// ```no_run
    /// use laravel_organization::prelude::*;
    ///
    /// # fn example(acme: &Organization) -> laravel::Result<()> {
    /// let currency: Option<String> = acme.settings().get("billing.currency")?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::InvalidSetting`] when the value doesn't decode as `T`.
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> laravel::Result<Option<T>> {
        let Some(value) = lookup(self.0, key) else {
            return Ok(None);
        };
        T::deserialize(value)
            .map(Some)
            .map_err(|error| invalid(key, &error))
    }

    /// The value at `key`, as `T`, or `default` when there's none.
    ///
    /// ```no_run
    /// use laravel_organization::prelude::*;
    ///
    /// # fn example(acme: &Organization) -> laravel::Result<()> {
    /// let currency = acme.settings().get_or("billing.currency", "USD".to_owned())?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::InvalidSetting`] when the value doesn't decode as `T`.
    pub fn get_or<T: DeserializeOwned>(&self, key: &str, default: T) -> laravel::Result<T> {
        Ok(self.get(key)?.unwrap_or(default))
    }

    /// Whether there's a value at `key`.
    ///
    /// ```no_run
    /// use laravel_organization::prelude::*;
    ///
    /// # fn example(acme: &Organization) {
    /// let configured = acme.settings().has("billing.currency");
    /// # }
    /// ```
    #[must_use]
    pub fn has(&self, key: &str) -> bool {
        lookup(self.0, key).is_some()
    }
}

/// The settings of one organization or project, to change, which
/// [`HasSettings::settings_mut`] returns. Each change saves the model.
#[must_use = "settings do nothing until you change them"]
pub struct SettingsMut<'a>(Owner<'a>);

enum Owner<'a> {
    Organization(&'a mut Organization),
    Project(&'a mut Project),
}

impl SettingsMut<'_> {
    fn json(&self) -> &Value {
        match &self.0 {
            Owner::Organization(organization) => &organization.settings,
            Owner::Project(project) => &project.settings,
        }
    }

    /// Puts `value` at `key`, making the objects on the way, and saves the model.
    ///
    /// ```no_run
    /// use laravel_organization::prelude::*;
    ///
    /// # async fn example(mut acme: Organization) -> laravel::Result<()> {
    /// acme.settings_mut().set("billing.currency", "EUR").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::InvalidSetting`] when `value` doesn't serialize as JSON, and the model's update's
    /// errors.
    pub async fn set(self, key: &str, value: impl Serialize) -> laravel::Result<()> {
        let value = serde_json::to_value(value).map_err(|error| invalid(key, &error))?;
        let mut settings = self.json().clone();
        put(&mut settings, key, value);
        self.save(settings).await
    }

    /// Removes the value at `key`, and saves the model if there was one.
    ///
    /// ```no_run
    /// use laravel_organization::prelude::*;
    ///
    /// # async fn example(mut acme: Organization) -> laravel::Result<()> {
    /// acme.settings_mut().forget("billing.currency").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The model's update's errors.
    pub async fn forget(self, key: &str) -> laravel::Result<()> {
        let mut settings = self.json().clone();
        if remove(&mut settings, key).is_none() {
            return Ok(());
        }
        self.save(settings).await
    }

    // ponytail: saves the whole document, so two concurrent `set`s of different keys can lose one;
    // a per-model lock, or the drivers' `json_set`, if that matters.
    async fn save(self, settings: Value) -> laravel::Result<()> {
        match self.0 {
            Owner::Organization(organization) => {
                central(|| update!(organization { settings: settings })).await
            }
            Owner::Project(project) => central(|| update!(project { settings: settings })).await,
        }
    }
}

fn invalid(key: &str, error: &impl std::fmt::Display) -> laravel::Error {
    Error::InvalidSetting {
        key: key.to_owned(),
        reason: error.to_string(),
    }
    .into()
}

/// The value at the dotted `key`, through nested objects.
fn lookup<'a>(settings: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.')
        .try_fold(settings, |node, segment| node.get(segment))
}

/// Puts `value` at the dotted `key`, replacing what isn't an object on the way with one.
fn put(settings: &mut Value, key: &str, value: Value) {
    let (parents, last) = key
        .rsplit_once('.')
        .map_or((None, key), |(parents, last)| (Some(parents), last));
    let mut node = settings;
    for segment in parents.into_iter().flat_map(|parents| parents.split('.')) {
        node = object(node)
            .entry(segment)
            .or_insert_with(|| Value::Object(Map::new()));
    }
    object(node).insert(last.to_owned(), value);
}

fn object(node: &mut Value) -> &mut Map<String, Value> {
    if !node.is_object() {
        *node = Value::Object(Map::new());
    }
    node.as_object_mut().expect("made an object above")
}

/// Removes the value at the dotted `key`, returning it.
fn remove(settings: &mut Value, key: &str) -> Option<Value> {
    let (parent, last) = match key.rsplit_once('.') {
        Some((parents, last)) => (
            parents
                .split('.')
                .try_fold(settings, |node, segment| node.get_mut(segment))?,
            last,
        ),
        None => (settings, key),
    };
    parent.as_object_mut()?.remove(last)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;

    use super::*;

    #[test]
    fn keys_are_paths_through_nested_objects() {
        let mut settings = json!({});
        put(&mut settings, "billing.currency", json!("EUR"));
        put(&mut settings, "billing.seats", json!(5));
        put(&mut settings, "theme", json!("dark"));
        assert_eq!(
            settings,
            json!({ "billing": { "currency": "EUR", "seats": 5 }, "theme": "dark" })
        );
        assert_eq!(lookup(&settings, "billing.seats"), Some(&json!(5)));
        assert_eq!(lookup(&settings, "billing.missing"), None);
        assert_eq!(lookup(&settings, "theme.color"), None);

        // A path through a value that isn't an object replaces it...
        put(&mut settings, "theme.color", json!("blue"));
        assert_eq!(settings["theme"], json!({ "color": "blue" }));

        assert_eq!(
            remove(&mut settings, "billing.currency"),
            Some(json!("EUR"))
        );
        assert_eq!(remove(&mut settings, "billing.currency"), None);
        assert_eq!(remove(&mut settings, "nothing.here"), None);
        assert_eq!(
            settings,
            json!({ "billing": { "seats": 5 }, "theme": { "color": "blue" } })
        );
    }

    #[test]
    fn a_value_reads_as_the_type_it_decodes_into() {
        let settings = json!({ "billing": { "seats": 5 } });
        let seats = lookup(&settings, "billing.seats").unwrap();
        assert_eq!(u32::deserialize(seats).unwrap(), 5);
        assert!(String::deserialize(seats).is_err());
    }
}
