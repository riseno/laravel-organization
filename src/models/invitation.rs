use std::ops::{Deref, DerefMut};

use hmac::{Hmac, KeyInit, Mac};
use laravel::crypt::Encrypter;
use laravel::db::{Condition, values};
use laravel::http::Request;
use laravel::mail::{self, Mailable};
use laravel::model::{BelongsTo, create, model, update};
use laravel::rate_limit;
use laravel::time::{Span, Timestamp};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::models::membership::{self, Member};
use crate::{
    Error, HasOrganizations, InvitationDeclined, InvitationRevoked, MemberInvited, MemberJoined,
    Organization, OrganizationConfig, Role, central, service_provider,
};

/// An invitation to an organization: by email for one address, a link for whoever holds it, or a
/// short code, as `PARK-4821`, for whoever types it.
///
/// [`Organization::invite`], [`Organization::invite_link`] and [`Organization::invite_code`] make
/// one, and return it as a [`NewInvitation`] with its token or code: the database keeps only its
/// hash. The page at its [`url`](NewInvitation::url) finds it by token and accepts it:
///
/// ```no_run
/// use laravel::auth::Authenticated;
/// use laravel::http::Redirect;
/// use laravel::routing::Params;
/// use laravel_organization::{HasOrganizations, Invitation};
/// # use laravel::model::model;
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
/// # impl HasOrganizations for User {}
///
/// // POST /invitations/{token}
/// pub async fn accept(user: Authenticated<User>, Params(token): Params<String>) -> laravel::Result<Redirect> {
///     let invitation = Invitation::find_by_token_or_fail(&token).await?;
///     invitation.accept(&*user).await?;
///     Ok(Redirect::to("/dashboard"))
/// }
/// ```
#[model]
#[derive(serde::Deserialize)]
pub struct Invitation {
    /// The invitation's key.
    pub id: i64,
    /// The organization it's to.
    pub organization_id: i64,
    /// What it is: an email invitation, a link or a code.
    pub kind: InvitationKind,
    /// The invited address, or `None` for a link or a code.
    pub email: Option<String>,
    /// The role the invitation gives.
    pub role: Role,
    /// The SHA-256 of the token in the invitation's URL, or the HMAC-SHA256 of its code keyed with
    /// `APP_KEY`.
    #[serde(skip)]
    pub(crate) token_hash: String,
    /// The application's own data, as the person a code is for, from
    /// [`metadata`](PendingInviteCode::metadata).
    pub metadata: Option<serde_json::Value>,
    /// Who sent it, when [`invited_by`](PendingInvitation::invited_by) named them.
    pub invited_by: Option<i64>,
    /// How many people joined through it. A link may be used again and again.
    #[default]
    pub uses: i64,
    /// When it stops working.
    pub expires_at: Option<Timestamp>,
    /// When its recipient accepted an email invitation.
    pub accepted_at: Option<Timestamp>,
    /// When its recipient declined an email invitation.
    pub declined_at: Option<Timestamp>,
    /// When it was revoked.
    pub revoked_at: Option<Timestamp>,
    /// When it was made.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,

    /// The organization it's to.
    #[belongs_to]
    pub organization: BelongsTo<Organization>,
}

impl Invitation {
    /// The invitation with this token, or `None`.
    ///
    /// ```no_run
    /// # async fn example(token: &str) -> laravel::Result<()> {
    /// let invitation = laravel_organization::Invitation::find_by_token(token).await?;
    /// # Ok(()) }
    /// ```
    pub async fn find_by_token(token: &str) -> laravel::Result<Option<Self>> {
        // A code is looked up by `find_by_code` alone, which counts the guesses...
        Self::find_by_hash(&[hash(token)], Self::kind.ne(InvitationKind::Code)).await
    }

    /// The invitation with this token.
    ///
    /// ```no_run
    /// # async fn example(token: &str) -> laravel::Result<()> {
    /// let invitation = laravel_organization::Invitation::find_by_token_or_fail(token).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`InvitationNotFound`](Error::InvitationNotFound), a `404`.
    pub async fn find_by_token_or_fail(token: &str) -> laravel::Result<Self> {
        Ok(Self::find_by_token(token)
            .await?
            .ok_or(Error::InvitationNotFound)?)
    }

    /// The open code invitation with this code, in any letter case, with or without its dash, or
    /// `None`, as for a code that's used up, revoked, declined or expired. Each lookup counts
    /// against the request's user and IP address, an IPv6 one by its /64, 10 an hour for a user
    /// and 50 for an address by default, on every server that shares the cache store, so codes
    /// can't be guessed: past that, the lookup fails with the framework's `429`, and the user waits.
    /// The provider's [`invitation_code_limits`](crate::OrganizationServiceProvider::invitation_code_limits)
    /// changes them. A request behind `IdentifyOrganization` with row-level security that looks
    /// one up commits even if it fails, so the count stands in a `database` cache store.
    ///
    /// ```no_run
    /// use laravel::http::{Json, Request};
    /// use laravel::routing::Params;
    /// use laravel_organization::Invitation;
    /// use serde_json::{Value, json};
    ///
    /// // GET /invites/{code}: what the code invites to, and no more of the invitation
    /// pub async fn show(Params(code): Params<String>, request: Request) -> laravel::Result<Json<Value>> {
    ///     let invitation = Invitation::find_by_code_or_fail(&request, &code).await?;
    ///     Ok(Json(json!({ "organization_id": invitation.organization_id, "role": invitation.role })))
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// The framework's `TooManyAttempts`, a `429`, past the limits.
    pub async fn find_by_code(request: &Request, code: &str) -> laravel::Result<Option<Self>> {
        count_code_lookup(request).await?;
        let open = Self::kind.eq(InvitationKind::Code) & Self::is_pending();
        Self::find_by_hash(&code_hashes(code)?, open).await
    }

    /// The invitation `condition` takes whose token or code hashes to one of `hashes`.
    async fn find_by_hash(
        hashes: &[String],
        condition: Condition,
    ) -> laravel::Result<Option<Self>> {
        let found =
            central(|| Self::first_where(Self::token_hash.is_in(hashes.to_vec()) & condition))
                .await?;
        Ok(found.filter(|invitation| {
            hashes
                .iter()
                .any(|hash| bool::from(invitation.token_hash.as_bytes().ct_eq(hash.as_bytes())))
        }))
    }

    /// The code invitation with this code, as [`find_by_code`](Self::find_by_code) finds it.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Invitation};
    /// # async fn example<U: HasOrganizations>(request: laravel::http::Request, nana: U) -> laravel::Result<()> {
    /// // POST /invites/{code}/accept
    /// Invitation::find_by_code_or_fail(&request, "park-4821").await?.accept(&nana).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`CodeNotFound`](Error::CodeNotFound), a `404`, for a code that isn't open, and the
    /// framework's `TooManyAttempts`, a `429`, past the limits.
    pub async fn find_by_code_or_fail(request: &Request, code: &str) -> laravel::Result<Self> {
        Ok(Self::find_by_code(request, code)
            .await?
            .ok_or(Error::CodeNotFound)?)
    }

    /// The invitations that may still be accepted: not accepted, declined, revoked or expired.
    ///
    /// ```no_run
    /// use laravel_organization::Invitation;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let pending = acme.invitations().filter(Invitation::is_pending()).get().await?;
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn is_pending() -> Condition {
        Self::not_closed() & (Self::expires_at.is_null() | Self::expires_at.is_future())
    }

    /// The invitations that lapsed: expired while open, never accepted, declined or revoked, as a
    /// code no one used before its `expires_in` was up. It reads the clock when it's called.
    ///
    /// ```no_run
    /// use laravel_organization::{Invitation, InvitationKind};
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let lapsed = Invitation::is_lapsed() & Invitation::kind.eq(InvitationKind::Code);
    /// let codes = acme.invitations().filter(lapsed).get().await?;
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn is_lapsed() -> Condition {
        Self::not_closed() & Self::expires_at.le(laravel::now().timestamp())
    }

    /// The invitations that [lapsed](Self::is_lapsed) after `since`, up to now, as a scheduled job
    /// finds those that lapsed since it last ran: one that lapsed at `since` itself was the last
    /// run's.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    /// use laravel_organization::Invitation;
    ///
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let yesterday = (laravel::now() - 1.days()).timestamp();
    /// let lapsed = acme.invitations().filter(Invitation::lapsed_since(yesterday)).get().await?;
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn lapsed_since(since: Timestamp) -> Condition {
        Self::is_lapsed() & Self::expires_at.gt(since)
    }

    /// The invitations not accepted, declined or revoked.
    fn not_closed() -> Condition {
        Self::accepted_at.is_null() & Self::declined_at.is_null() & Self::revoked_at.is_null()
    }

    /// Holds the invitation's row until the transaction it's in ends, if the database has it
    /// `open` still, and else fails with why it's closed: so neither a server that doesn't share
    /// the join lock nor a copy read before another closed it can use or close it again.
    async fn lock_open(&self, open: Condition) -> laravel::Result<()> {
        let id = self.id;
        let locked = central(|| {
            Self::query()
                .filter(Self::id.eq(id) & open)
                .update_values(values! { updated_at: laravel::now() })
        })
        .await?;
        if locked == 0 {
            let stored = central(|| Self::find_or_fail(id)).await?;
            // A transaction's snapshot from before may still show it open...
            let closed = stored.check_open().err();
            return Err(closed.unwrap_or(Error::InvitationClosed("accepted")).into());
        }
        Ok(())
    }

    /// Whether it's a link, which anyone holding it may use until it expires.
    ///
    /// ```no_run
    /// # fn example(invitation: laravel_organization::Invitation) {
    /// let shareable = invitation.is_link();
    /// # }
    /// ```
    #[must_use]
    pub fn is_link(&self) -> bool {
        self.kind == InvitationKind::Link
    }

    /// Makes `user` a member with the invitation's role. An email invitation must be for the
    /// user's address; it and a code are used up, and a link stays open for others.
    ///
    /// ```no_run
    /// # use laravel_organization::{HasOrganizations, Invitation};
    /// # async fn example<U: HasOrganizations>(invitation: Invitation, dana: U) -> laravel::Result<()> {
    /// let member = invitation.accept(&dana).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`InvitationExpired`](Error::InvitationExpired),
    /// [`InvitationClosed`](Error::InvitationClosed),
    /// [`WrongRecipient`](Error::WrongRecipient), [`Suspended`](Error::Suspended),
    /// [`AlreadyAMember`](Error::AlreadyAMember) and [`SeatLimitReached`](Error::SeatLimitReached).
    pub async fn accept(&self, user: &impl HasOrganizations) -> laravel::Result<Member> {
        self.check_open()?;
        if let Some(email) = &self.email {
            let theirs = user
                .invitation_email()
                .ok_or(Error::NoEmail(std::any::type_name_of_val(user)))?;
            if !theirs.trim().eq_ignore_ascii_case(email) {
                return Err(Error::WrongRecipient {
                    email: email.clone(),
                }
                .into());
            }
        }
        let organization = central(|| Organization::find_or_fail(self.organization_id)).await?;
        if organization.trashed() {
            return Err(Error::InvitationClosed("revoked").into());
        }
        if organization.suspended() {
            return Err(Error::Suspended {
                organization: organization.name,
            }
            .into());
        }
        let (row, invitation) = service_provider::one_join_at_a_time(&organization, || async {
            // Read again under the lock: another accept of an email invitation may have used it...
            let mut invitation = central(|| Self::find_or_fail(self.id)).await?;
            invitation.check_open()?;
            if user.is_member_of(&organization).await? {
                return Err(Error::AlreadyAMember {
                    organization: organization.name.clone(),
                }
                .into());
            }
            service_provider::check_seats(&organization, 1).await?;
            let row = central(|| {
                laravel::db::transaction(async |_| {
                    // The database keeps an email invitation and a code to one use, and a revoked
                    // link closed, whatever reached the lock...
                    invitation.lock_open(Self::is_pending()).await?;
                    let row = membership::join(&organization, user.user_id(), self.role).await?;
                    if invitation.is_link() {
                        update!(invitation { uses += 1 }).await?;
                    } else {
                        update!(invitation {
                            uses += 1,
                            accepted_at: laravel::now()
                        })
                        .await?;
                    }
                    Ok(row)
                })
            })
            .await?;
            Ok((row, invitation))
        })
        .await?;

        MemberJoined {
            organization,
            user_id: user.user_id(),
            role: self.role,
            invitation: Some(invitation),
        }
        .dispatch()
        .await?;
        Ok(Member {
            user_id: user.user_id(),
            role: self.role,
            inherited: false,
            joined_at: row.created_at,
        })
    }

    /// Turns down an email invitation or a code.
    ///
    /// ```no_run
    /// # async fn example(mut invitation: laravel_organization::Invitation) -> laravel::Result<()> {
    /// invitation.decline().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`LinkCannotBeDeclined`](Error::LinkCannotBeDeclined), and the errors of an invitation
    /// that's closed.
    pub async fn decline(&mut self) -> laravel::Result<()> {
        if self.is_link() {
            return Err(Error::LinkCannotBeDeclined.into());
        }
        self.check_open()?;
        central(|| {
            laravel::db::transaction(async |_| {
                self.lock_open(Self::is_pending()).await?;
                update!(self {
                    declined_at: laravel::now()
                })
                .await
            })
        })
        .await?;
        InvitationDeclined {
            invitation: self.clone(),
        }
        .dispatch()
        .await
    }

    /// Withdraws the invitation, so nobody can accept it.
    ///
    /// ```no_run
    /// # async fn example(mut invitation: laravel_organization::Invitation) -> laravel::Result<()> {
    /// invitation.revoke().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`InvitationClosed`](Error::InvitationClosed) when it was accepted, declined or revoked
    /// already.
    pub async fn revoke(&mut self) -> laravel::Result<()> {
        if let Some(closed) = self.closed() {
            return Err(Error::InvitationClosed(closed).into());
        }
        central(|| {
            laravel::db::transaction(async |_| {
                self.lock_open(Self::not_closed()).await?;
                update!(self {
                    revoked_at: laravel::now()
                })
                .await
            })
        })
        .await?;
        InvitationRevoked {
            invitation: self.clone(),
        }
        .dispatch()
        .await
    }

    /// How the invitation was closed, if it was.
    fn closed(&self) -> Option<&'static str> {
        if self.revoked_at.is_some() {
            Some("revoked")
        } else if self.accepted_at.is_some() {
            Some("accepted")
        } else if self.declined_at.is_some() {
            Some("declined")
        } else {
            None
        }
    }

    fn check_open(&self) -> Result<(), Error> {
        if let Some(closed) = self.closed() {
            return Err(Error::InvitationClosed(closed));
        }
        if self
            .expires_at
            .is_some_and(|expires_at| expires_at <= laravel::now().timestamp())
        {
            return Err(Error::InvitationExpired);
        }
        Ok(())
    }
}

/// What each kind of invitation is made with.
struct Options {
    organization: Organization,
    role: Role,
    expires_in: Option<Span>,
    invited_by: Option<i64>,
    /// The inviter's name, for the email.
    inviter: Option<String>,
    metadata: Option<serde_json::Value>,
}

impl Options {
    fn new(organization: Organization) -> Self {
        Self {
            organization,
            role: Role::Member,
            expires_in: None,
            invited_by: None,
            inviter: None,
            metadata: None,
        }
    }

    async fn create(
        self,
        kind: InvitationKind,
        email: Option<String>,
    ) -> laravel::Result<NewInvitation> {
        let role = Role::from_name(self.role.name())?;
        if role == Role::Owner {
            return Err(Error::OwnerIsTransferred.into());
        }
        let now = laravel::now();
        let expires_at = match self.expires_in {
            Some(span) => now.checked_add(span)?,
            None => now.checked_add(
                *laravel::config()
                    .section::<OrganizationConfig>()
                    .invitation_lifetime,
            )?,
        };
        let mut taken = 0;
        let (invitation, plain_text_token) = loop {
            let token = match kind {
                InvitationKind::Code => new_code(),
                _ => laravel::str::random(40),
            };
            let token_hash = match kind {
                // The current key's, which comes first...
                InvitationKind::Code => code_hashes(&token)?.swap_remove(0),
                _ => hash(&token),
            };
            // In a savepoint, so a code another invitation has doesn't end an outer transaction...
            let stored = central(|| {
                laravel::db::transaction(async |_| {
                    create!(Invitation {
                        organization_id: self.organization.id,
                        kind,
                        email: email.clone(),
                        role,
                        token_hash,
                        metadata: self.metadata.clone(),
                        invited_by: self.invited_by,
                        expires_at: expires_at.timestamp(),
                    })
                    .await
                })
            })
            .await;
            match stored {
                Err(error) if taken < 5 && laravel::db::is_unique_violation(&error) => taken += 1,
                stored => break (stored?, token),
            }
        };
        MemberInvited {
            organization: self.organization,
            invitation: invitation.clone(),
        }
        .dispatch()
        .await?;
        Ok(NewInvitation {
            invitation,
            plain_text_token,
        })
    }
}

/// The SHA-256 of a token, in hex, as the `token_hash` column keeps it.
fn hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// A code's letters, which leave out `I` and `O`, read as `1` and `0`.
const CODE_LETTERS: &str = "ABCDEFGHJKLMNPQRSTUVWXYZ";

/// A new code, four letters and four digits, as `PARK-4821`: 24⁴ × 10⁴, about 3.3 billion.
fn new_code() -> String {
    let (mut letters, mut digits) = (String::new(), String::new());
    while letters.len() < 4 || digits.len() < 4 {
        // `random`'s characters are uniform, so those of each set it gives are too...
        for character in laravel::str::random(64).chars() {
            if CODE_LETTERS.contains(character) && letters.len() < 4 {
                letters.push(character);
            } else if character.is_ascii_digit() && digits.len() < 4 {
                digits.push(character);
            }
        }
    }
    format!("{letters}-{digits}")
}

/// The hashes a code may be kept as: its HMAC-SHA256 keyed with `APP_KEY`, then with each of
/// `APP_PREVIOUS_KEYS`, for a code made before a rotation. Keyed, as a code is short enough that a
/// copy of the database's rows, with a plain hash, would give every code away to whoever tried them
/// all.
fn code_hashes(code: &str) -> laravel::Result<Vec<String>> {
    let code = normalized_code(code);
    let keys = Encrypter::from_config(&laravel::config().app)?;
    Ok(keys
        .keys()
        .map(|key| {
            let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key");
            mac.update(b"laravel_organization:code:");
            mac.update(code.as_bytes());
            hex::encode(mac.finalize().into_bytes())
        })
        .collect())
}

/// A code as it's hashed, whatever its case, dashes and spaces: `park 4821` is `PARK4821`.
fn normalized_code(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| character.to_ascii_uppercase())
        .collect()
}

/// Counts a code lookup against the request's user, then its IP address, refusing one past either
/// limit: a user past theirs uses none of what the address leaves the others behind it.
async fn count_code_lookup(request: &Request) -> laravel::Result<()> {
    crate::rls::commit_even_on_error();
    let tenancy = service_provider::tenancy().await?;
    let (per_user, per_ip) = tenancy.code_limits;
    if let Some(user) = (tenancy.users.current)(request).await? {
        let user = format!("laravel_organization:codes:user:{user}");
        rate_limit::attempt(&user, per_user).await??;
    }
    let ip = format!("laravel_organization:codes:ip:{}", request.ip_network());
    rate_limit::attempt(&ip, per_ip).await??;
    Ok(())
}

/// An invitation just made, with its token in plain text, as Sanctum's `NewAccessToken` has: the
/// database keeps only the token's hash, so this is the one time the token and its
/// [`url`](Self::url) can be had, or a code's code. It dereferences to the [`Invitation`].
///
/// ```no_run
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let link = acme.invite_link().create().await?;
/// println!("Share {}", link.url());
/// assert!(link.is_link());
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub struct NewInvitation {
    /// The stored invitation.
    pub invitation: Invitation,
    /// The token in the invitation's URL, or a code invitation's code, as `PARK-4821`.
    pub plain_text_token: String,
}

impl NewInvitation {
    /// The page that accepts it, from `ORGANIZATION_INVITATION_URL`, for an email invitation or a
    /// link.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let url = acme.invite_link().create().await?.url(); // "https://example.com/invitations/Xq3..."
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn url(&self) -> String {
        let path = laravel::config()
            .section::<OrganizationConfig>()
            .invitation_url
            .replace("{token}", &self.plain_text_token);
        laravel::url::to(&path)
    }
}

impl Deref for NewInvitation {
    type Target = Invitation;

    fn deref(&self) -> &Invitation {
        &self.invitation
    }
}

impl DerefMut for NewInvitation {
    fn deref_mut(&mut self) -> &mut Invitation {
        &mut self.invitation
    }
}

/// An email invitation that [`Organization::invite`] started. It gives `Role::Member` and lasts
/// `ORGANIZATION_INVITATION_LIFETIME` unless you say otherwise:
///
/// ```no_run
/// use laravel::time::ToSpan;
/// use laravel_organization::Role;
///
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// acme.invite("dana@example.com")
///     .as_role(Role::Admin)
///     .expires_in(3.days())
///     .send()
///     .await?;
/// # Ok(()) }
/// ```
#[must_use = "an invitation does nothing until you `send` it"]
pub struct PendingInvitation {
    email: String,
    options: Options,
}

/// An invitation link that [`Organization::invite_link`] started. It gives `Role::Member` and
/// lasts `ORGANIZATION_INVITATION_LIFETIME` unless you say otherwise:
///
/// ```no_run
/// use laravel_organization::Role;
///
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let link = acme.invite_link().as_role(Role::Member).create().await?;
/// # Ok(()) }
/// ```
#[must_use = "an invitation link does nothing until you `create` it"]
pub struct PendingInviteLink {
    options: Options,
}

/// A code invitation that [`Organization::invite_code`] started: a short code, as `PARK-4821`,
/// that whoever types it may accept once, without an address to match, until it expires or is
/// revoked. It gives `Role::Member` and lasts `ORGANIZATION_INVITATION_LIFETIME` unless you say
/// otherwise:
///
/// ```no_run
/// use laravel::time::ToSpan;
/// use laravel_organization::Role;
///
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let invitation = acme
///     .invite_code()
///     .as_role(Role::Member)
///     .metadata(serde_json::json!({ "person_id": 7 }))
///     .expires_in(7.days())
///     .create()
///     .await?;
/// let code = &invitation.plain_text_token; // "PARK-4821"
/// # Ok(()) }
/// ```
#[must_use = "a code does nothing until you `create` it"]
pub struct PendingInviteCode {
    options: Options,
}

/// What an [`Invitation`] is.
///
/// ```no_run
/// use laravel_organization::{Invitation, InvitationKind};
///
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let codes = acme.invitations().filter(Invitation::kind.eq(InvitationKind::Code)).get().await?;
/// # Ok(()) }
/// ```
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, laravel::Enum,
)]
#[serde(rename_all = "snake_case")]
pub enum InvitationKind {
    /// For one address, used once: [`Organization::invite`].
    Email,
    /// For whoever holds it, until it expires or is revoked: [`Organization::invite_link`].
    Link,
    /// A short code for whoever types it, used once: [`Organization::invite_code`].
    Code,
}

macro_rules! options {
    ($type:ty, $start:literal) => {
        impl $type {
            /// The role the invitation gives: `Role::Member` unless you say otherwise.
            ///
            /// ```no_run
            /// # async fn example(acme: laravel_organization::Organization) {
            #[doc = concat!("let pending = acme.", $start, ".as_role(laravel_organization::Role::Admin);")]
            /// # }
            /// ```
            pub fn as_role(mut self, role: impl Into<Role>) -> Self {
                self.options.role = role.into();
                self
            }

            /// How long the invitation lasts, as `7.days()`.
            ///
            /// ```no_run
            /// use laravel::time::ToSpan;
            /// # async fn example(acme: laravel_organization::Organization) {
            #[doc = concat!("let pending = acme.", $start, ".expires_in(7.days());")]
            /// # }
            /// ```
            pub fn expires_in(mut self, span: Span) -> Self {
                self.options.expires_in = Some(span);
                self
            }

            /// Who invites, which the invitation keeps as `invited_by`, and its email names by
            /// their `name` column.
            ///
            /// ```no_run
            /// # use laravel_organization::HasOrganizations;
            /// # async fn example<U: HasOrganizations>(acme: laravel_organization::Organization, taylor: U) {
            #[doc = concat!("let pending = acme.", $start, ".invited_by(&taylor);")]
            /// # }
            /// ```
            pub fn invited_by(mut self, user: &impl HasOrganizations) -> Self {
                self.options.invited_by = Some(user.user_id());
                self.options.inviter = crate::user::text_column(user, "name");
                self
            }

            /// Data of the application's own, which the invitation keeps as `metadata`, as the
            /// person it's for.
            ///
            /// ```no_run
            /// # async fn example(acme: laravel_organization::Organization) {
            #[doc = concat!("let pending = acme.", $start, r#".metadata(serde_json::json!({ "person_id": 7 }));"#)]
            /// # }
            /// ```
            pub fn metadata(mut self, metadata: serde_json::Value) -> Self {
                self.options.metadata = Some(metadata);
                self
            }
        }
    };
}

options!(PendingInvitation, r#"invite("dana@example.com")"#);
options!(PendingInviteLink, "invite_link()");
options!(PendingInviteCode, "invite_code()");

impl PendingInvitation {
    pub(crate) fn new(organization: Organization, email: String) -> Self {
        Self {
            email: email.trim().to_lowercase(),
            options: Options::new(organization),
        }
    }

    /// Stores the invitation and emails its link, with the `organization::mail.invitation` view.
    /// The email is the only place its token goes, besides the [`NewInvitation`] it returns.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let invitation = acme.invite("dana@example.com").send().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`AlreadyAMember`](Error::AlreadyAMember) and [`AlreadyInvited`](Error::AlreadyInvited)
    /// for an address that's in already, and [`SeatLimitReached`](Error::SeatLimitReached) when
    /// the members and pending invitations fill the plan's seats.
    pub async fn send(self) -> laravel::Result<NewInvitation> {
        let organization = self.options.organization.clone();
        let email = self.email.clone();
        let inviter = self.options.inviter.clone();
        let invitation =
            service_provider::one_join_at_a_time(&organization, || self.store()).await?;
        if let Err(error) = mail::to(email.as_str())
            .send(InvitationMail::new(
                organization.name.clone(),
                inviter,
                &invitation,
            ))
            .await
        {
            // So that sending again doesn't find it pending...
            central(|| invitation.invitation.clone().delete_quietly()).await?;
            return Err(error);
        }
        Ok(invitation)
    }

    /// Stores the invitation, once the address and the seats are checked.
    async fn store(self) -> laravel::Result<NewInvitation> {
        let organization = &self.options.organization;
        if let Some(user) = service_provider::user_by_email(&self.email).await?
            && membership::role_of(organization, user).await?.is_some()
        {
            return Err(Error::AlreadyAMember {
                organization: organization.name.clone(),
            }
            .into());
        }
        let pending = || {
            organization
                .invitations()
                .filter(Invitation::is_pending() & Invitation::email.is_not_null())
        };
        let invited = pending().filter(Invitation::email.eq(self.email.as_str()));
        if central(|| invited.exists()).await? {
            return Err(Error::AlreadyInvited {
                email: self.email,
                organization: organization.name.clone(),
            }
            .into());
        }
        let pending = central(|| pending().count()).await?;
        service_provider::check_seats(organization, pending + 1).await?;
        self.options
            .create(InvitationKind::Email, Some(self.email))
            .await
    }
}

impl PendingInviteLink {
    pub(crate) fn new(organization: Organization) -> Self {
        Self {
            options: Options::new(organization),
        }
    }

    /// Stores the link. Share its [`url`](NewInvitation::url).
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let link = acme.invite_link().create().await?;
    /// println!("{}", link.url());
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the invitation can't be stored.
    pub async fn create(self) -> laravel::Result<NewInvitation> {
        self.options.create(InvitationKind::Link, None).await
    }
}

impl PendingInviteCode {
    pub(crate) fn new(organization: Organization) -> Self {
        Self {
            options: Options::new(organization),
        }
    }

    /// Stores the code. Share its [`plain_text_token`](NewInvitation::plain_text_token), as
    /// `PARK-4821`: it's shown this once.
    ///
    /// ```no_run
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let invitation = acme.invite_code().create().await?;
    /// println!("Join Acme with the code {}", invitation.plain_text_token);
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the code can't be stored.
    pub async fn create(self) -> laravel::Result<NewInvitation> {
        self.options.create(InvitationKind::Code, None).await
    }
}

/// The email an invitation sends, with the `organization::mail.invitation` view. Override the
/// view at `resources/views/vendor/organization/mail/invitation.html`.
///
/// ```no_run
/// use laravel::mail;
/// use laravel_organization::InvitationMail;
///
/// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
/// let fake = mail::fake();
/// acme.invite("dana@example.com").send().await?;
/// fake.assert_sent_where::<InvitationMail>(|sent| sent.mailable().organization == "Acme");
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, Mailable)]
#[mail(
    subject = "You're invited to join {organization}",
    view = "organization::mail.invitation"
)]
pub struct InvitationMail {
    /// The organization's name.
    pub organization: String,
    /// The `name` of the user who invites, when
    /// [`invited_by`](PendingInvitation::invited_by) named one who has it.
    pub inviter: Option<String>,
    /// The address it's for.
    pub email: String,
    /// The role it gives.
    pub role: String,
    /// The page that accepts it.
    pub url: String,
    /// When it expires, in UTC, as `2026-12-16 14:30 UTC`.
    pub expires_on: Option<String>,
}

impl InvitationMail {
    fn new(organization: String, inviter: Option<String>, invitation: &NewInvitation) -> Self {
        Self {
            organization,
            inviter,
            email: invitation.email.clone().unwrap_or_default(),
            role: invitation.role.to_string(),
            url: invitation.url(),
            expires_on: invitation
                .expires_at
                .map(|expires_at| expires_at.strftime("%Y-%m-%d %H:%M UTC").to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_kept_as_its_sha256() {
        assert_eq!(
            hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
