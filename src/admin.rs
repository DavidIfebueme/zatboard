use crate::identity::validate_display_name;
use crate::store::{Store, StoreError};
use crate::wallet::parse_shielded_recipient;

pub fn init_admin(store: &Store, reply: &str, name: &str, now: i64) -> Result<i64, AdminError> {
    parse_shielded_recipient(reply).map_err(|_| AdminError::InvalidReply)?;
    validate_display_name(name).map_err(|_| AdminError::InvalidName)?;
    let user_id = match store.user_by_reply(reply)? {
        Some(user) => {
            store.set_admin(user.id, true)?;
            user.id
        }
        None => store.create_user(reply, name, true, now)?,
    };
    store.ensure_root(user_id, now)?;
    Ok(user_id)
}

#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    #[error("invalid admin reply address")]
    InvalidReply,
    #[error("invalid admin display name")]
    InvalidName,
    #[error(transparent)]
    Store(#[from] StoreError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const REPLY: &str =
        "ztestsapling1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfhgwqu";

    #[test]
    fn rejects_invalid_input_and_is_idempotent() {
        let dir = tempdir().unwrap();
        let store = Store::open(&dir.path().join("zatboard.db")).unwrap();
        assert!(matches!(
            init_admin(&store, "not-an-address", "admin", 10),
            Err(AdminError::InvalidReply)
        ));
        assert!(matches!(
            init_admin(&store, REPLY, "A", 10),
            Err(AdminError::InvalidName)
        ));

        let first = init_admin(&store, REPLY, "admin", 10).unwrap();
        let second = init_admin(&store, REPLY, "admin", 20).unwrap();
        assert_eq!(first, second);
        assert!(store.user_by_id(first).unwrap().unwrap().is_admin);
        assert!(store.node(1).unwrap().is_some());
    }
}
