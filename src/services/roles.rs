//! The three project roles, in increasing authority.
//!
//! * viewer: read the project, list its files, search its knowledge
//! * editor: also write knowledge, upload and delete files, edit the title and description
//! * admin: also manage members and choose the embedding model
//!
//! The owner is not a role. `documents.owner_id` is the authority, and both questions below
//! take ownership as a separate argument so the two are never confused.

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Role {
    Viewer,
    Editor,
    Admin,
}

impl Role {
    pub const NAMES: &str = "viewer, editor, admin";

    /// None for anything that is not a role a member can hold, `owner` included.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "viewer" => Some(Self::Viewer),
            "editor" => Some(Self::Editor),
            "admin" => Some(Self::Admin),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Editor => "editor",
            Self::Admin => "admin",
        }
    }
}

/// May this user write knowledge, files, or the project's own text?
pub fn can_write(is_owner: bool, role: Option<Role>) -> bool {
    is_owner || role >= Some(Role::Editor)
}

/// May this user manage members, or change the embedding model?
///
/// Stricter than `can_write`: an editor who could grant roles could promote themselves.
pub fn can_administer(is_owner: bool, role: Option<Role>) -> bool {
    is_owner || role >= Some(Role::Admin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_may_do_what() {
        let cases = [
            (true, None, true, true),
            (false, Some("admin"), true, true),
            (false, Some("editor"), true, false),
            (false, Some("viewer"), false, false),
            (false, Some("owner"), false, false),
            (false, None, false, false),
        ];
        for (is_owner, name, write, administer) in cases {
            let role = name.and_then(Role::parse);
            assert_eq!(can_write(is_owner, role), write, "{name:?}");
            assert_eq!(can_administer(is_owner, role), administer, "{name:?}");
        }
    }
}
