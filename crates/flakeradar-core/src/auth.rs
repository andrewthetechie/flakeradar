//! Caller identity, Access levels, Scopes and the password rule.
//!
//! The types here are shared by the server and the database layer. A Caller is
//! whoever made a request, an Access level says what that Caller may do, and a
//! Scope names the Repos the Caller can see and act on.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeSet;
use std::fmt;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use crate::federated::LoginMethod;
use crate::identity::{IdentityError, normalize_repo};

/// The fewest characters a password may hold.
pub const PASSWORD_MIN_CHARS: usize = 12;

/// The most bytes a password may hold.
///
/// A password is sent to Argon2 on every login and change, so an unbounded
/// string would let one request spend arbitrary CPU. 1024 bytes is far
/// more than a password manager generates while bounding the work.
pub const PASSWORD_MAX_BYTES: usize = 1024;

/// What a Caller may do inside its Scope.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "lowercase")]
#[schema(rename_all = "lowercase")]
pub enum AccessLevel {
    /// May read Repo data and the quarantine list.
    Read,
    /// May read and write Repo data; includes [`Self::Read`].
    Write,
    /// May manage Users, API tokens and read the Audit log.
    Admin,
}

impl AccessLevel {
    /// Every stored spelling, in ascending privilege order.
    pub const ALL: [Self; 3] = [Self::Read, Self::Write, Self::Admin];

    /// The spelling the database and JSON wire use.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Admin => "admin",
        }
    }

    /// Parses a stored or wire spelling.
    #[must_use]
    pub fn from_wire(text: &str) -> Option<Self> {
        match text {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            "admin" => Some(Self::Admin),
            _ => None,
        }
    }

    /// Whether this level includes reading Repo data.
    #[must_use]
    pub const fn can_read(self) -> bool {
        matches!(self, Self::Read | Self::Write | Self::Admin)
    }

    /// Whether this level includes writing Repo data.
    #[must_use]
    pub const fn can_write(self) -> bool {
        matches!(self, Self::Write | Self::Admin)
    }

    /// Whether this level may manage the instance.
    #[must_use]
    pub const fn is_admin(self) -> bool {
        matches!(self, Self::Admin)
    }
}

impl fmt::Display for AccessLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The Repos a Caller can see and act on: all of them, or a list of normalized
/// names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Every Repo, including ones created later.
    All,
    /// Only the named Repos, each a normalized Repo path.
    Repos(BTreeSet<String>),
}

impl Scope {
    /// A Scope covering every Repo.
    #[must_use]
    pub fn all() -> Self {
        Self::All
    }

    /// Builds a Scope from the `all_repos` flag and a list of Repo names.
    ///
    /// A list is normalized to lowercase Repo paths, sorted and deduplicated.
    /// When `all_repos` is true the list is ignored. A request handler that
    /// accepts the flag and a list from a client must refuse the contradiction
    /// before it builds a Scope here.
    ///
    /// # Errors
    ///
    /// Returns [`IdentityError::Repo`] when one of the names is not a valid Repo.
    pub fn from_parts(
        all_repos: bool,
        repos: impl IntoIterator<Item = String>,
    ) -> Result<Self, IdentityError> {
        if all_repos {
            return Ok(Self::All);
        }
        let mut names = BTreeSet::new();
        for raw in repos {
            let _ = names.insert(normalize_repo(&raw)?);
        }
        Ok(Self::Repos(names))
    }

    /// A Scope of exactly these Repo names, each normalized.
    ///
    /// # Errors
    ///
    /// Returns [`IdentityError::Repo`] when one of the names is not a valid Repo.
    pub fn from_repos(repos: impl IntoIterator<Item = String>) -> Result<Self, IdentityError> {
        Self::from_parts(false, repos)
    }

    /// Whether this Scope covers every Repo.
    #[must_use]
    pub fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    /// Whether this Scope covers every Repo in `other`.
    ///
    /// [`Self::All`] covers every Scope. A list of Repos covers another list
    /// when every Repo of the other list is in this one, and never covers
    /// [`Self::All`].
    #[must_use]
    pub fn covers(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::All, _) => true,
            (Self::Repos(_), Self::All) => false,
            (Self::Repos(names), Self::Repos(other)) => other.is_subset(names),
        }
    }

    /// Whether `repo` is inside this Scope.
    ///
    /// A name outside the Scope compares as an absent Repo, so callers answer
    /// their usual 404. The name is normalized before the lookup.
    #[must_use]
    pub fn contains(&self, repo: &str) -> bool {
        match self {
            Self::All => true,
            Self::Repos(names) => normalize_repo(repo).is_ok_and(|name| names.contains(&name)),
        }
    }

    /// The Repo names this Scope lists, empty for [`Self::All`].
    #[must_use]
    pub fn repo_names(&self) -> Vec<String> {
        match self {
            Self::All => Vec::new(),
            Self::Repos(names) => names.iter().cloned().collect(),
        }
    }

    /// Whether the Scope names no Repo at all and does not cover all of them.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Repos(names) if names.is_empty())
    }
}

/// The kind of Caller an Audit event records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(rename_all = "snake_case")]
pub enum CallerKind {
    /// A User signed in with a session.
    User,
    /// An API token.
    ApiToken,
    /// The CLI.
    Cli,
    /// The server itself where a change has no request.
    System,
    /// A request with no valid credential.
    Anonymous,
}

impl CallerKind {
    /// The spelling the database and JSON wire use.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::ApiToken => "api_token",
            Self::Cli => "cli",
            Self::System => "system",
            Self::Anonymous => "anonymous",
        }
    }

    /// Parses a stored or wire spelling.
    #[must_use]
    pub fn from_wire(text: &str) -> Option<Self> {
        match text {
            "user" => Some(Self::User),
            "api_token" => Some(Self::ApiToken),
            "cli" => Some(Self::Cli),
            "system" => Some(Self::System),
            "anonymous" => Some(Self::Anonymous),
            _ => None,
        }
    }
}

impl fmt::Display for CallerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether an audited action succeeded was refused or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
#[schema(rename_all = "lowercase")]
pub enum AuditOutcome {
    /// The action happened.
    Ok,
    /// The Caller was not allowed to do it.
    Denied,
    /// The action was attempted and failed.
    Failed,
}

impl AuditOutcome {
    /// The spelling the database and JSON wire use.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Denied => "denied",
            Self::Failed => "failed",
        }
    }

    /// Parses a stored or wire spelling.
    #[must_use]
    pub fn from_wire(text: &str) -> Option<Self> {
        match text {
            "ok" => Some(Self::Ok),
            "denied" => Some(Self::Denied),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Whoever made a request: a User, an API token, or one of the special
/// internal callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// What kind of credential the Caller used.
    pub kind: CallerKind,
    /// The User's or API token's id, when the credential carries one.
    pub id: Option<i64>,
    /// The username, token name or internal name for the Audit log.
    pub name: String,
    /// What the Caller may do inside its Scope.
    pub access: AccessLevel,
    /// The Repos the Caller can see and act on.
    pub scope: Scope,
    /// The MCP client's name, when the request came from one.
    pub client_name: Option<String>,
    /// The API token secret's id, when the request used one.
    pub secret_id: Option<i64>,
}

impl Caller {
    /// A signed-in User.
    #[must_use]
    pub fn user(id: i64, username: impl Into<String>, access: AccessLevel, scope: Scope) -> Self {
        Self {
            kind: CallerKind::User,
            id: Some(id),
            name: username.into(),
            access,
            scope,
            client_name: None,
            secret_id: None,
        }
    }

    /// An API token, identified by its token id and presented secret id.
    #[must_use]
    pub fn api_token(
        id: i64,
        name: impl Into<String>,
        access: AccessLevel,
        scope: Scope,
        secret_id: i64,
    ) -> Self {
        Self {
            kind: CallerKind::ApiToken,
            id: Some(id),
            name: name.into(),
            access,
            scope,
            client_name: None,
            secret_id: Some(secret_id),
        }
    }

    /// The Caller of a CLI command.
    #[must_use]
    pub fn cli() -> Self {
        Self {
            kind: CallerKind::Cli,
            id: None,
            name: "cli".to_owned(),
            access: AccessLevel::Admin,
            scope: Scope::All,
            client_name: None,
            secret_id: None,
        }
    }

    /// The Caller of a server-side change with no request.
    #[must_use]
    pub fn system() -> Self {
        Self {
            kind: CallerKind::System,
            id: None,
            name: "system".to_owned(),
            access: AccessLevel::Admin,
            scope: Scope::All,
            client_name: None,
            secret_id: None,
        }
    }

    /// Whether the Caller may read `repo`.
    #[must_use]
    pub fn can_read(&self, repo: &str) -> bool {
        self.scope.contains(repo)
    }

    /// Whether the Caller may write `repo`.
    #[must_use]
    pub fn can_write(&self, repo: &str) -> bool {
        self.access.can_write() && self.scope.contains(repo)
    }

    /// Whether the Caller is an admin User session.
    #[must_use]
    pub fn is_admin_session(&self) -> bool {
        self.kind == CallerKind::User && self.access.is_admin()
    }

    /// Whether the Caller may make a human-only write such as a quarantine.
    ///
    /// Only a User with write access may; an API token never may.
    #[must_use]
    pub fn can_make_human_write(&self) -> bool {
        self.kind == CallerKind::User && self.access.can_write()
    }

    /// Whether the Caller's Scope covers every Repo.
    #[must_use]
    pub fn covers_all_repos(&self) -> bool {
        self.scope.is_all()
    }
}

/// Why a password is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PasswordError {
    /// The password is shorter than [`PASSWORD_MIN_CHARS`].
    #[error("password must be at least {PASSWORD_MIN_CHARS} characters long")]
    TooShort,
    /// The password is longer than [`PASSWORD_MAX_BYTES`] bytes.
    #[error("password must be at most {PASSWORD_MAX_BYTES} bytes long")]
    TooLong,
    /// The password has no letter.
    #[error("password must contain a letter")]
    MissingLetter,
    /// The password has no digit.
    #[error("password must contain a digit")]
    MissingDigit,
    /// The password has no special character.
    #[error("password must contain a special character")]
    MissingSpecial,
}

/// Checks a password against the password policy.
///
/// A password has at least [`PASSWORD_MIN_CHARS`] characters, with a letter, a
/// digit and a special character (anything that is neither alphanumeric nor
/// whitespace control).
///
/// # Errors
///
/// Returns the first rule the password breaks, in the order length, letter,
/// digit, special character.
pub fn validate_password(password: &str) -> Result<(), PasswordError> {
    let length = password.chars().count();
    if length < PASSWORD_MIN_CHARS {
        return Err(PasswordError::TooShort);
    }
    if password.len() > PASSWORD_MAX_BYTES {
        return Err(PasswordError::TooLong);
    }
    let letter = password.chars().any(char::is_alphabetic);
    if !letter {
        return Err(PasswordError::MissingLetter);
    }
    let digit = password.chars().any(char::is_numeric);
    if !digit {
        return Err(PasswordError::MissingDigit);
    }
    let special = password
        .chars()
        .any(|ch| !ch.is_alphanumeric() && !ch.is_control());
    if !special {
        return Err(PasswordError::MissingSpecial);
    }
    Ok(())
}

/// A User as an admin route serves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the admin User item's wire shape; each flag is its own JSON field"
)]
pub struct UserOut {
    /// The User's id.
    pub id: i64,
    /// The username as it was created.
    pub username: String,
    /// What the User may do inside its Scope.
    pub access_level: AccessLevel,
    /// Whether the User's Scope covers every Repo.
    pub all_repos: bool,
    /// The Repo names in the User's Scope.
    pub repos: Vec<String>,
    /// Whether the User must choose a new password before other routes answer.
    pub must_change_password: bool,
    /// Whether the User has second-factor codes enrolled; false until PR 2.
    pub totp_enabled: bool,
    /// Whether wrong authenticator codes have blocked further ones for now, so
    /// only a recovery code or a 2FA reset signs the User in.
    pub second_factor_blocked: bool,
    /// When an admin disabled the User, or `None` while active.
    pub disabled_at: Option<DateTime<Utc>>,
    /// When the User was created.
    pub created_at: DateTime<Utc>,
    /// The username that created the User.
    pub created_by_name: String,
    /// When the User last signed in.
    pub last_login_at: Option<DateTime<Utc>>,
    /// How the User signs in.
    pub login_method: LoginMethod,
    /// When the User last signed in through the provider, if ever.
    pub last_provider_login_at: Option<DateTime<Utc>>,
    /// The provider groups from the last login, or `None` when unknown.
    pub provider_groups: Option<Vec<String>>,
    /// When the User's live single-use link expires, if one exists.
    pub link_expires_at: Option<DateTime<Utc>>,
}

/// The status an API token has at a moment in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
#[schema(rename_all = "lowercase")]
pub enum TokenStatus {
    /// Usable and not close to expiry.
    Active,
    /// Usable and expires within 14 days.
    Expiring,
    /// Past its expiry.
    Expired,
    /// Revoked and never usable again.
    Revoked,
}

impl TokenStatus {
    /// The spelling the JSON wire uses.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Expiring => "expiring",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
        }
    }
}

impl fmt::Display for TokenStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One secret belonging to an API token, without the secret itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ApiTokenSecretOut {
    /// The secret's id.
    pub id: i64,
    /// The last four characters of the presented secret.
    pub hint: String,
    /// When this secret was created.
    pub created_at: DateTime<Utc>,
    /// When this secret stops being valid, or `None` while it is current.
    pub valid_until: Option<DateTime<Utc>>,
    /// When this secret was last used.
    pub last_used_at: Option<DateTime<Utc>>,
}

/// An API token as an admin route serves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ApiTokenOut {
    /// The token's id.
    pub id: i64,
    /// The token's name.
    pub name: String,
    /// What the token may do inside its Scope.
    pub access_level: AccessLevel,
    /// Whether the token's Scope covers every Repo.
    pub all_repos: bool,
    /// The Repo names in the token's Scope.
    pub repos: Vec<String>,
    /// When the token was created.
    pub created_at: DateTime<Utc>,
    /// The username that created the token.
    pub created_by: String,
    /// When the token expires, or `None` when it never does.
    pub expires_at: Option<DateTime<Utc>>,
    /// When the token was revoked, or `None` while it is not.
    pub revoked_at: Option<DateTime<Utc>>,
    /// The token's status now.
    pub status: TokenStatus,
    /// Every secret the token has held, newest first.
    pub secrets: Vec<ApiTokenSecretOut>,
}

/// A newly created or rotated token secret, shown once.
///
/// The raw secret is redacted from `Debug` so a log line or panic message that
/// formats this value cannot leak it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ApiTokenCreatedOut {
    /// The token without its raw secret.
    pub token: ApiTokenOut,
    /// The raw secret, shown only in this answer.
    pub secret: String,
}

impl fmt::Debug for ApiTokenCreatedOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiTokenCreatedOut")
            .field("token", &self.token)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// One entry of the Audit log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AuditEventOut {
    /// The entry's id.
    pub id: i64,
    /// When the action happened.
    pub at: DateTime<Utc>,
    /// What kind of Caller acted.
    pub caller_kind: CallerKind,
    /// The User's or API token's id, when known.
    pub caller_id: Option<i64>,
    /// The username, token name or internal name.
    pub caller_name: String,
    /// The MCP client's name, when the action came from one.
    pub client_name: Option<String>,
    /// The API token secret's id, when one was used.
    pub secret_id: Option<i64>,
    /// What was attempted, such as `token.create`.
    pub action: String,
    /// The Repo the action named, when it named one.
    pub repo: Option<String>,
    /// The target of the action, when it had one.
    pub target: Option<String>,
    /// Whether the action succeeded, was refused or failed.
    pub outcome: AuditOutcome,
    /// The client's IP address, when known.
    pub ip: Option<String>,
    /// Extra structured facts that hold no secret.
    pub detail: Option<Value>,
}

/// One day's read count for a Caller, Repo and action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AuditReadCountOut {
    /// The UTC day the reads happened on.
    pub day: NaiveDate,
    /// What kind of Caller read.
    pub caller_kind: CallerKind,
    /// The User's or API token's id, when known.
    pub caller_id: Option<i64>,
    /// The username, token name or internal name.
    pub caller_name: String,
    /// The MCP client's name, when the read came from one.
    pub client_name: Option<String>,
    /// The API token secret's id, when one was used.
    pub secret_id: Option<i64>,
    /// The Repo read, or `None` for a listing across the Scope.
    pub repo: Option<String>,
    /// The read action, such as `read.tests`.
    pub action: String,
    /// How many reads matched.
    pub count: i64,
}

/// A page of Users.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UserListOut {
    /// The page's Users.
    pub items: Vec<UserOut>,
    /// The total matching Users.
    pub total: i64,
}

/// A page of API tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ApiTokenListOut {
    /// The page's tokens.
    pub items: Vec<ApiTokenOut>,
    /// The total matching tokens.
    pub total: i64,
}

/// A page of Audit entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AuditEventListOut {
    /// The page's entries.
    pub items: Vec<AuditEventOut>,
    /// The total matching entries.
    pub total: i64,
}

/// A page of daily read counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AuditReadListOut {
    /// The page's read counts.
    pub items: Vec<AuditReadCountOut>,
    /// The total matching rows.
    pub total: i64,
}

#[cfg(test)]
mod tests {
    use super::{
        AccessLevel, AuditOutcome, Caller, CallerKind, PasswordError, Scope, TokenStatus,
        validate_password,
    };

    #[test]
    fn access_levels_parse_and_print_their_wire_spelling() {
        for level in AccessLevel::ALL {
            assert_eq!(AccessLevel::from_wire(level.as_str()), Some(level));
            assert_eq!(level.to_string(), level.as_str());
        }
        assert_eq!(AccessLevel::from_wire("Admin"), None);
        assert!(AccessLevel::Read.can_read());
        assert!(!AccessLevel::Read.can_write());
        assert!(AccessLevel::Write.can_write());
        assert!(!AccessLevel::Write.is_admin());
        assert!(AccessLevel::Admin.is_admin());
    }

    #[test]
    fn a_scope_normalizes_deduplicates_and_checks_membership() {
        let scope = Scope::from_repos([
            "Acme/App".to_owned(),
            " acme/app ".to_owned(),
            "Other/Repo".to_owned(),
        ])
        .expect("valid names build a scope");
        assert_eq!(
            scope.repo_names(),
            vec!["acme/app".to_owned(), "other/repo".to_owned()]
        );
        assert!(scope.contains("ACME/APP"));
        assert!(!scope.contains("acme/missing"));
        assert!(!scope.contains("not a repo"));
        assert!(!scope.is_all());
        assert!(Scope::all().is_all());
        assert!(Scope::all().contains("anything/here"));
        assert!(Scope::from_repos([]).expect("empty set").is_empty());
        assert!(!scope.is_empty());
        assert!(!Scope::all().is_empty());
    }

    #[test]
    fn a_caller_carries_its_kind_level_and_scope() {
        let token = Caller::api_token(4, "ci", AccessLevel::Read, Scope::all(), 9);
        assert_eq!(token.kind, CallerKind::ApiToken);
        assert!(token.covers_all_repos());
        assert!(token.can_read("acme/app"));
        assert!(!token.can_write("acme/app"));
        assert!(!token.is_admin_session());
        assert!(!token.can_make_human_write());

        let write_token = Caller::api_token(5, "ci", AccessLevel::Write, Scope::all(), 10);
        assert!(write_token.can_write("acme/app"));
        assert!(!write_token.can_make_human_write());
        let write_user = Caller::user(2, "writer", AccessLevel::Write, Scope::all());
        assert!(write_user.can_make_human_write());
        let read_user = Caller::user(3, "reader", AccessLevel::Read, Scope::all());
        assert!(!read_user.can_make_human_write());
    }

    #[test]
    fn every_caller_kind_outcome_and_status_prints_and_parses_its_wire_spelling() {
        for kind in [
            CallerKind::User,
            CallerKind::ApiToken,
            CallerKind::Cli,
            CallerKind::System,
            CallerKind::Anonymous,
        ] {
            assert_eq!(CallerKind::from_wire(kind.as_str()), Some(kind));
            assert_eq!(kind.to_string(), kind.as_str());
        }
        assert_eq!(CallerKind::from_wire("bogus"), None);
        for outcome in [AuditOutcome::Ok, AuditOutcome::Denied, AuditOutcome::Failed] {
            assert_eq!(AuditOutcome::from_wire(outcome.as_str()), Some(outcome));
        }
        assert_eq!(AuditOutcome::from_wire("bogus"), None);
        for status in [
            TokenStatus::Active,
            TokenStatus::Expiring,
            TokenStatus::Expired,
            TokenStatus::Revoked,
        ] {
            assert_eq!(status.to_string(), status.as_str());
        }
        let system = Caller::system();
        assert_eq!(system.kind, CallerKind::System);
        assert!(system.covers_all_repos());
        assert!(!system.can_make_human_write());
        let user = Caller::user(1, "alice", AccessLevel::Write, Scope::all());
        assert_eq!(user.kind, CallerKind::User);
        assert!(user.can_make_human_write());
        assert_eq!(AccessLevel::from_wire("nonsense"), None);
    }

    #[test]
    fn every_password_rule_prints_its_sentence() {
        assert!(PasswordError::TooShort.to_string().contains("12"));
        assert!(PasswordError::TooLong.to_string().contains("1024"));
        assert!(PasswordError::MissingLetter.to_string().contains("letter"));
        assert!(PasswordError::MissingDigit.to_string().contains("digit"));
        assert!(
            PasswordError::MissingSpecial
                .to_string()
                .contains("special")
        );
    }

    #[test]
    fn the_password_rule_names_the_first_broken_requirement() {
        assert_eq!(validate_password("short1!"), Err(PasswordError::TooShort));
        assert_eq!(
            validate_password("123456789012"),
            Err(PasswordError::MissingLetter)
        );
        assert_eq!(
            validate_password("abcdefghijkl"),
            Err(PasswordError::MissingDigit)
        );
        assert_eq!(
            validate_password("abcdefghij12"),
            Err(PasswordError::MissingSpecial)
        );
        assert_eq!(validate_password("abcdefghij1!"), Ok(()));
        assert_eq!(validate_password("éééééééééé١!"), Ok(()));
        assert_eq!(
            validate_password(&"a".repeat(1025)),
            Err(PasswordError::TooLong)
        );
        assert_eq!(
            validate_password(&format!("{}1!", "é".repeat(511))),
            Ok(()),
            "1024 bytes is the maximum"
        );
        assert_eq!(
            validate_password(&format!("{}1!", "é".repeat(512))),
            Err(PasswordError::TooLong),
            "the maximum counts bytes, not characters"
        );
        assert_eq!(TokenStatus::Active.to_string(), "active");
    }
}

#[cfg(kani)]
mod proofs;
