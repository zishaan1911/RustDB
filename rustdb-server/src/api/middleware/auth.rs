use axum::Extension;

use crate::api::dto::error::ApiError;
use crate::error::DbError;
use crate::security::auth::rbac::{has_permission, Permission};
use crate::security::auth::verification::AuthContext;

/// `auth` is `None` when the server runs without API keys: everything is allowed.
pub fn require(auth: &Option<Extension<AuthContext>>, needed: Permission) -> Result<(), ApiError> {
    match auth {
        Some(Extension(ctx)) if !has_permission(&ctx.role, needed.clone()) => Err(ApiError(DbError::Forbidden(
            format!("role {:?} lacks {:?} permission", ctx.role, needed),
        ))),
        _ => Ok(()),
    }
}

/// Transaction owner: the key id, or `None` when auth is off.
pub fn owner(auth: &Option<Extension<AuthContext>>) -> Option<String> {
    auth.as_ref().map(|Extension(ctx)| ctx.key_id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::auth::api_key::ApiRole;

    fn ctx(role: ApiRole) -> Option<Extension<AuthContext>> {
        Some(Extension(AuthContext { key_id: "k".into(), role, issued_at: 0 }))
    }

    #[test]
    fn role_rules() {
        assert!(require(&None, Permission::Admin).is_ok());
        assert!(require(&ctx(ApiRole::ReadOnly), Permission::Read).is_ok());
        assert!(require(&ctx(ApiRole::ReadOnly), Permission::Admin).is_err());
        assert!(require(&ctx(ApiRole::ReadWrite), Permission::Write).is_ok());
        assert!(require(&ctx(ApiRole::ReadWrite), Permission::Admin).is_err());
        assert!(require(&ctx(ApiRole::Admin), Permission::Admin).is_ok());
        assert_eq!(owner(&ctx(ApiRole::Admin)).as_deref(), Some("k"));
        assert_eq!(owner(&None), None);
    }
}
