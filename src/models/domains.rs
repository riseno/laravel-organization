use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::StreamExt as _;
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::RData;
use laravel::context::Context;
use laravel::model::{create, model, update};
use laravel::time::Timestamp;
use laravel_core::context::Internals as _;

use crate::service_provider::Tenancy;
use crate::{
    DomainUnverified, DomainVerified, Error, Organization, OrganizationConfig, Role, central,
    service_provider,
};

/// The name the TXT record goes under, before the domain, unless configured.
const RECORD: &str = "_laravel-organization";

/// The text the TXT record holds, before the token, unless configured.
const VALUE: &str = "laravel-organization-verification=";

/// A custom domain of an organization's, as `app.acme.com`, which names it in the `domain`
/// resolver once its TXT record is verified.
///
/// ```no_run
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let mut domain = acme.domains().add("app.acme.com").await?;
/// let record = domain.txt_record(); // publish `record.name` TXT `record.value`
/// // Once it's published...
/// assert!(domain.verify().await?);
/// # Ok(()) }
/// ```
///
/// It's kept in the central database's `organization_domains`, so the `domain` resolver finds it
/// before it knows the organization.
#[model(table = "organization_domains")]
#[derive(serde::Deserialize)]
pub struct Domain {
    /// The domain's key.
    pub id: i64,
    /// The organization it names.
    pub organization_id: i64,
    /// The domain, in lower case, as `app.acme.com`.
    pub domain: String,
    /// What the TXT record must hold, after its prefix.
    pub token: String,
    /// When its TXT record was found, or `None` while it's unverified.
    pub verified_at: Option<Timestamp>,
    /// The domain while it's verified, else `None`: the column is unique, so only one
    /// organization can have it verified, however many verify it at once.
    #[serde(skip)]
    pub(crate) verified_domain: Option<String>,
    /// When its TXT record was last looked up.
    pub checked_at: Option<Timestamp>,
    /// The role users with a verified address here may [join](crate::HasOrganizations::join)
    /// with, which [`auto_join`](Organization::auto_join) sets, or `None` when they may not.
    pub auto_join_role: Option<Role>,
    /// Whether they join by themselves once their address is verified.
    #[default]
    pub auto_join_at_signup: bool,
    /// When it was added.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

/// The TXT record that verifies a [`Domain`], for the organization to publish at its DNS host.
///
/// ```no_run
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let record = acme.domains().add("app.acme.com").await?.txt_record();
/// println!("{record}"); // _laravel-organization.app.acme.com TXT "laravel-organization-verification=.."
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct TxtRecord {
    /// The record's name, as `_laravel-organization.app.acme.com` by default.
    pub name: String,
    /// What it holds, as `laravel-organization-verification=4f9c..` by default.
    pub value: String,
}

impl fmt::Display for TxtRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} TXT \"{}\"", self.name, self.value)
    }
}

impl Domain {
    /// The TXT record to publish, named as
    /// [`verification_record`](crate::OrganizationServiceProvider::verification_record) or the
    /// environment says.
    ///
    /// ```no_run
    /// # fn example(domain: laravel_organization::Domain) {
    /// let record = domain.txt_record();
    /// # }
    /// ```
    #[must_use]
    pub fn txt_record(&self) -> TxtRecord {
        // Outside the application, as in a `tokio::spawn`ed task, the default record, which
        // `verify` accepts too...
        let context = Context::current();
        let config = context
            .as_ref()
            .map(|context| context.config().section::<OrganizationConfig>());
        self.record(
            config
                .and_then(|config| config.verification_record.as_deref())
                .unwrap_or(RECORD),
            config
                .and_then(|config| config.verification_prefix.as_deref())
                .unwrap_or(VALUE),
        )
    }

    fn record(&self, name: &str, prefix: &str) -> TxtRecord {
        TxtRecord {
            name: format!("{name}.{}", self.domain),
            value: format!("{prefix}{}", self.token),
        }
    }

    /// Whether its TXT record was found.
    ///
    /// ```no_run
    /// # fn example(domain: laravel_organization::Domain) {
    /// let resolves = domain.verified();
    /// # }
    /// ```
    #[must_use]
    pub fn verified(&self) -> bool {
        self.verified_at.is_some()
    }

    /// Looks the TXT record up, and keeps whether it's there: a domain whose record is found is
    /// verified, and one whose record is gone isn't any more. The
    /// [`txt_record`](Self::txt_record) counts, and so does the default one,
    /// `_laravel-organization` with `laravel-organization-verification=`, which a domain may have
    /// published before the application named its own.
    ///
    /// ```no_run
    /// # async fn example(mut domain: laravel_organization::Domain) -> laravel::Result<()> {
    /// if domain.verify().await? {
    ///     // app.acme.com names Acme now...
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::DomainTaken`] when another organization has the domain verified, and the
    /// lookup's own failure, which leaves the domain as it was.
    pub async fn verify(&mut self) -> laravel::Result<bool> {
        let record = self.txt_record();
        let default = self.record(RECORD, VALUE);
        let dns = service_provider::tenancy().await?.dns();
        let found = published(&*dns, &record).await?
            || (record != default && published(&*dns, &default).await?);
        let domain = self;
        let now = laravel::now().timestamp();
        let verified_at = if found {
            domain.verified_at.or(Some(now))
        } else {
            None
        };
        let verified_domain = verified_at.map(|_| domain.domain.clone());
        let id = domain.id;
        // In a savepoint, so the unique column's refusal, when another organization has it
        // verified, doesn't end a transaction around it. Only the write that changes the row as
        // stored tells, so a check at once with another, from a copy read before it, doesn't
        // tell twice...
        let saved = central(|| {
            laravel::db::transaction(async |_| {
                let other = if found {
                    Domain::verified_at.is_null()
                } else {
                    Domain::verified_at.is_not_null()
                };
                let row = Domain::query().filter(Domain::id.eq(id) & other);
                let changed = update!(row {
                    verified_at: verified_at
                })
                .await?
                    == 1;
                update!(domain {
                    verified_at: verified_at,
                    verified_domain: verified_domain,
                    checked_at: now
                })
                .await?;
                Ok(changed)
            })
        })
        .await;
        let changed = match saved {
            Err(error) if laravel::db::is_unique_violation(&error) => {
                return Err(Error::DomainTaken {
                    domain: domain.domain.clone(),
                }
                .into());
            }
            saved => saved?,
        };

        if changed {
            let organization =
                central(|| Organization::find_or_fail(domain.organization_id)).await?;
            if found {
                DomainVerified {
                    organization,
                    domain: domain.clone(),
                }
                .dispatch()
                .await?;
            } else {
                DomainUnverified {
                    organization,
                    domain: domain.clone(),
                }
                .dispatch()
                .await?;
            }
        }
        Ok(found)
    }
}

/// Whether `record` is among the TXT records under its name.
async fn published(dns: &dyn Dns, record: &TxtRecord) -> laravel::Result<bool> {
    let values = dns.txt(&record.name).await?;
    Ok(values.iter().any(|value| value.trim() == record.value))
}

impl Organization {
    /// The organization's custom domains.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let domain = acme.domains().add("app.acme.com").await?;
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn domains(&self) -> Domains<'_> {
        Domains(self)
    }
}

/// An organization's custom domains, which [`Organization::domains`] returns.
///
/// ```no_run
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// for domain in acme.domains().all().await? {
///     println!("{} {}", domain.domain, if domain.verified() { "verified" } else { "pending" });
/// }
/// # Ok(()) }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Domains<'a>(&'a Organization);

impl Domains<'_> {
    /// Adds `domain`, unverified, with a token for its TXT record. Adding one the organization
    /// has returns it.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let record = acme.domains().add("app.acme.com").await?.txt_record();
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::InvalidDomain`] for something that isn't a domain name, such as a URL.
    pub async fn add(&self, domain: &str) -> laravel::Result<Domain> {
        let domain = normalize(domain)?;
        if let Some(existing) = self.find(&domain).await? {
            return Ok(existing);
        }
        // In a savepoint, so that when another server adds it first, its row is the one returned...
        let created = central(|| {
            laravel::db::transaction(async |_| {
                create!(Domain {
                    organization_id: self.0.id,
                    domain: domain.clone(),
                    token: laravel::str::random(32).to_lowercase(),
                })
                .await
            })
        })
        .await;
        match created {
            Err(error) if laravel::db::is_unique_violation(&error) => {
                self.find(&domain).await?.ok_or(error)
            }
            created => created,
        }
    }

    /// The organization's domain named `domain`, verified or not.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let domain = acme.domains().find("app.acme.com").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::InvalidDomain`] for something that isn't a domain name.
    pub async fn find(&self, domain: &str) -> laravel::Result<Option<Domain>> {
        let domain = normalize(domain)?;
        central(|| {
            Domain::query()
                .filter(Domain::organization_id.eq(self.0.id) & Domain::domain.eq(domain))
                .first()
        })
        .await
    }

    /// Every domain of the organization's, oldest first.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let verified = acme.domains().all().await?.into_iter().filter(|domain| domain.verified());
    /// # Ok(()) }
    /// ```
    pub async fn all(&self) -> laravel::Result<Vec<Domain>> {
        central(|| {
            Domain::query()
                .filter(Domain::organization_id.eq(self.0.id))
                .order_by(Domain::id)
                .get()
        })
        .await
    }

    /// [Verifies](Domain::verify) the organization's domain named `domain`.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let verified = acme.domains().verify("app.acme.com").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::DomainNotFound`] when the organization hasn't added it, and
    /// [`Domain::verify`]'s.
    pub async fn verify(&self, domain: &str) -> laravel::Result<bool> {
        self.find_or_fail(domain).await?.verify().await
    }

    /// Removes the organization's domain named `domain`, which then names it no more.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// acme.domains().remove("app.acme.com").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::DomainNotFound`] when the organization hasn't added it.
    pub async fn remove(&self, domain: &str) -> laravel::Result<()> {
        let domain = self.find_or_fail(domain).await?;
        central(|| domain.delete()).await
    }

    pub(crate) async fn find_or_fail(&self, domain: &str) -> laravel::Result<Domain> {
        self.find(domain).await?.ok_or_else(|| {
            Error::DomainNotFound {
                domain: domain.to_owned(),
                organization: self.0.name.clone(),
            }
            .into()
        })
    }
}

/// `domain` in lower case without a trailing dot, if it's a domain name.
fn normalize(domain: &str) -> Result<String, Error> {
    let normalized = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    let labels_ok = normalized.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    });
    if !labels_ok || !normalized.contains('.') || normalized.len() > 253 {
        return Err(Error::InvalidDomain {
            domain: domain.to_owned(),
        });
    }
    Ok(normalized)
}

/// Looks up TXT records, for [`Domain::verify`]. [`SystemDns`] asks the system's resolver;
/// [`FakeDns`] answers from what a test publishes.
///
/// ```no_run
/// use laravel_organization::{Dns, async_trait};
///
/// struct Cloudflare;
///
/// #[async_trait]
/// impl Dns for Cloudflare {
///     async fn txt(&self, name: &str) -> laravel::Result<Vec<String>> {
///         // Ask Cloudflare's DNS over HTTPS...
///         # let _ = name;
///         Ok(Vec::new())
///     }
/// }
/// ```
///
/// Register it with [`OrganizationServiceProvider::dns`](crate::OrganizationServiceProvider::dns).
#[async_trait::async_trait]
pub trait Dns: Send + Sync + 'static {
    /// The values of the TXT records named `name`, each record's strings joined; none when there
    /// are none.
    async fn txt(&self, name: &str) -> laravel::Result<Vec<String>>;
}

/// The default [`Dns`]: the system's resolver configuration, through hickory-resolver.
///
/// ```
/// let dns = laravel_organization::SystemDns;
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemDns;

#[async_trait::async_trait]
impl Dns for SystemDns {
    // ponytail: a resolver for each lookup, so no cache between them; keep one if lookups get
    // frequent.
    async fn txt(&self, name: &str) -> laravel::Result<Vec<String>> {
        let resolver = TokioResolver::builder_tokio()?.build()?;
        match resolver.txt_lookup(format!("{name}.")).await {
            Ok(lookup) => Ok(lookup
                .answers()
                .iter()
                .filter_map(|record| match &record.data {
                    RData::TXT(txt) => Some(
                        txt.txt_data
                            .iter()
                            .map(|text| String::from_utf8_lossy(text))
                            .collect(),
                    ),
                    _ => None,
                })
                .collect()),
            Err(error) if error.is_no_records_found() => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }
}

/// A [`Dns`] for tests, which answers with the records [`publish`](Self::publish) gave it and
/// nothing else, so no test asks the network. [`dns::fake`](crate::dns::fake) gives the
/// application one:
///
/// ```no_run
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let dns = laravel_organization::dns::fake();
///
/// let mut domain = acme.domains().add("app.acme.com").await?;
/// dns.publish(domain.txt_record());
/// assert!(domain.verify().await?);
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, Default)]
pub struct FakeDns(Arc<Mutex<HashMap<String, Vec<String>>>>);

impl FakeDns {
    /// Publishes `record`, next to the records published under its name.
    ///
    /// ```
    /// use laravel_organization::{FakeDns, TxtRecord};
    ///
    /// FakeDns::default().publish(TxtRecord { name: "_laravel-organization.app.acme.com".into(), value: "x".into() });
    /// ```
    pub fn publish(&self, record: TxtRecord) {
        self.records()
            .entry(record.name)
            .or_default()
            .push(record.value);
    }

    /// Removes every record named `name`.
    ///
    /// ```
    /// laravel_organization::FakeDns::default().unpublish("_laravel-organization.app.acme.com");
    /// ```
    pub fn unpublish(&self, name: &str) {
        self.records().remove(name);
    }

    fn records(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<String>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait::async_trait]
impl Dns for FakeDns {
    async fn txt(&self, name: &str) -> laravel::Result<Vec<String>> {
        Ok(self.records().get(name).cloned().unwrap_or_default())
    }
}

/// Makes the application look custom domains' TXT records up in a [`FakeDns`], from now on, and
/// returns it for the test to [`publish`](FakeDns::publish) records on, as `mail::fake()` returns
/// the mail fake. Only this application's lookups use it, so tests running at once don't share
/// records:
///
/// ```no_run
/// use laravel::testing::prelude::*;
///
/// #[laravel::test]
/// async fn a_published_record_verifies_the_domain(_app: Application) -> laravel::Result<()> {
///     let dns = laravel_organization::dns::fake();
///     # let acme: laravel_organization::Organization = todo!();
///     let mut domain = acme.domains().add("app.acme.com").await?;
///
///     dns.publish(domain.txt_record());
///     assert!(domain.verify().await?);
///     Ok(())
/// }
/// ```
///
/// # Panics
///
/// Outside an application that registers the
/// [`OrganizationServiceProvider`](crate::OrganizationServiceProvider).
#[must_use = "publish records on the fake, as in `let dns = dns::fake();`"]
pub fn fake() -> FakeDns {
    let tenancy = Context::current()
        .and_then(|context| context.services().built::<Tenancy>())
        .expect(
            "`laravel_organization::dns::fake()` needs an application that registers the OrganizationServiceProvider, as a `#[laravel::test]` does",
        );
    let fake = FakeDns::default();
    *tenancy
        .fake_dns
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(fake.clone());
    fake
}

/// Checks every domain's TXT record again, for `organization:verify-domains`, and returns how
/// many are verified and how many lookups failed.
pub(crate) async fn verify_all() -> laravel::Result<(usize, usize)> {
    let domains = central(|| Domain::query().order_by(Domain::id).get()).await?;
    // A few lookups at once, so a slow name server holds up only its own...
    let mut checks = futures_util::stream::iter(domains)
        .map(|mut domain| async move { (domain.verify().await, domain) })
        .buffer_unordered(8);
    let (mut verified, mut failed) = (0, 0);
    while let Some((checked, domain)) = checks.next().await {
        match checked {
            Ok(true) => verified += 1,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(domain = domain.domain, %error, "a domain couldn't be checked");
                failed += 1;
            }
        }
    }
    Ok((verified, failed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_domain_is_a_host_name_in_lower_case() {
        assert_eq!(normalize(" App.Acme.COM. ").unwrap(), "app.acme.com");
        for bad in [
            "https://acme.com",
            "acme",
            "acme..com",
            "-acme.com",
            "acme.com/x",
            "",
        ] {
            assert!(normalize(bad).is_err(), "{bad}");
        }
    }
}
