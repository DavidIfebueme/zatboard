use crate::body::{Mode, Perm};
use crate::store::{Acl, NewNode, Node, NodeKind, Store, StoreError, User, Visibility, ROOT_ID};

pub const MAX_PATH_BYTES: usize = 96;
pub const MAX_DEPTH: usize = 6;
pub const MAX_NAME_BYTES: usize = 32;
pub const MAX_CONTENT_BYTES: usize = 200;

const EMPTY_DIRECTORY: &str = "(empty directory)";
const EMPTY_FILE: &str = "(empty file)";
const EMPTY_HISTORY: &str = "(no messages)";

#[derive(Clone)]
pub struct Fs {
    store: Store,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    components: Vec<String>,
}

impl Path {
    pub fn parse(input: &str) -> Result<Self, FsError> {
        if input.len() > MAX_PATH_BYTES {
            return Err(FsError::Invalid("path is too long".to_string()));
        }
        let Some(rest) = input.strip_prefix('/') else {
            return Err(FsError::Invalid("path must be absolute".to_string()));
        };
        if rest.is_empty() {
            return Ok(Self {
                components: Vec::new(),
            });
        }
        let mut components = Vec::new();
        for component in rest.split('/') {
            if component.is_empty() {
                return Err(FsError::Invalid("empty path component".to_string()));
            }
            if component == "." || component == ".." {
                return Err(FsError::Invalid("relative path component".to_string()));
            }
            if component.contains('\0') {
                return Err(FsError::Invalid("path contains a NUL byte".to_string()));
            }
            if !component
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            {
                return Err(FsError::Invalid("invalid name".to_string()));
            }
            if component.len() > MAX_NAME_BYTES {
                return Err(FsError::Invalid("name is too long".to_string()));
            }
            components.push(component.to_string());
        }
        if components.len() > MAX_DEPTH {
            return Err(FsError::Invalid("path is too deep".to_string()));
        }
        Ok(Self { components })
    }

    pub fn is_root(&self) -> bool {
        self.components.is_empty()
    }

    pub fn display(&self) -> String {
        format!("/{}", self.components.join("/"))
    }

    fn split(&self) -> Option<(Path, &str)> {
        let (name, parents) = self.components.split_last()?;
        Some((
            Path {
                components: parents.to_vec(),
            },
            name.as_str(),
        ))
    }
}

impl Fs {
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    pub fn ls(&self, user: &User, path: &str) -> Result<String, FsError> {
        let path = Path::parse(path)?;
        let directory = self.resolve(&path)?;
        if !self.readable(user, &directory)? {
            return Err(FsError::NotFound);
        }
        if directory.kind != NodeKind::Directory {
            return Err(FsError::Invalid("not a directory".to_string()));
        }
        let mut names = Vec::new();
        for node in self.store.children(directory.id)? {
            if self.can_read(user, &node)? {
                names.push(match node.kind {
                    NodeKind::Directory => format!("{}/", node.name),
                    NodeKind::File => node.name,
                });
            }
        }
        names.sort();
        if names.is_empty() {
            Ok(EMPTY_DIRECTORY.to_string())
        } else {
            Ok(names.join("\n"))
        }
    }

    pub fn cat(&self, user: &User, path: &str) -> Result<String, FsError> {
        let path = Path::parse(path)?;
        let node = self.resolve(&path)?;
        if !self.readable(user, &node)? {
            return Err(FsError::NotFound);
        }
        if node.kind != NodeKind::File {
            return Err(FsError::Invalid("not a file".to_string()));
        }
        Ok(match node.content {
            Some(content) if !content.is_empty() => content,
            _ => EMPTY_FILE.to_string(),
        })
    }

    pub fn mkdir(&self, user: &User, path: &str, now: i64) -> Result<String, FsError> {
        let path = Path::parse(path)?;
        let (parent_path, name) = path
            .split()
            .ok_or_else(|| FsError::Invalid("cannot create the root".to_string()))?;
        let parent = self.resolve(&parent_path)?;
        if !self.readable(user, &parent)? {
            return Err(FsError::NotFound);
        }
        if !self.can_write(user, &parent)? {
            return Err(FsError::Denied);
        }
        if parent.kind != NodeKind::Directory {
            return Err(FsError::Invalid("not a directory".to_string()));
        }
        if self.store.child(parent.id, name)?.is_some() {
            return Err(FsError::Exists);
        }
        self.store
            .create_node(NewNode {
                parent_id: parent.id,
                name,
                kind: NodeKind::Directory,
                owner_id: user.id,
                visibility: Visibility::Private,
                content: None,
                now,
            })
            .map_err(create_error)?;
        self.store
            .audit(Some(user.id), "fs.mkdir", Some(&path.display()), now)?;
        Ok("created".to_string())
    }

    pub fn write(
        &self,
        user: &User,
        path: &str,
        data: &str,
        force: bool,
        now: i64,
    ) -> Result<String, FsError> {
        if data.len() > MAX_CONTENT_BYTES {
            return Err(FsError::TooLarge);
        }
        let path = Path::parse(path)?;
        let (parent_path, name) = path
            .split()
            .ok_or_else(|| FsError::Invalid("cannot write the root".to_string()))?;
        let parent = self.resolve(&parent_path)?;
        if !self.readable(user, &parent)? {
            return Err(FsError::NotFound);
        }
        if !self.can_write(user, &parent)? {
            return Err(FsError::Denied);
        }
        if parent.kind != NodeKind::Directory {
            return Err(FsError::Invalid("not a directory".to_string()));
        }
        match self.store.child(parent.id, name)? {
            Some(existing) => {
                if existing.kind != NodeKind::File {
                    return Err(FsError::Invalid("not a file".to_string()));
                }
                if !force {
                    return Err(FsError::Exists);
                }
                if !self.writable(user, &existing)? {
                    return Err(FsError::Denied);
                }
                self.store.update_content(existing.id, data, now)?;
            }
            None => {
                self.store
                    .create_node(NewNode {
                        parent_id: parent.id,
                        name,
                        kind: NodeKind::File,
                        owner_id: user.id,
                        visibility: Visibility::Private,
                        content: Some(data),
                        now,
                    })
                    .map_err(create_error)?;
            }
        }
        self.store
            .audit(Some(user.id), "fs.write", Some(&path.display()), now)?;
        Ok("written".to_string())
    }

    pub fn rm(&self, user: &User, path: &str, now: i64) -> Result<String, FsError> {
        let path = Path::parse(path)?;
        let (parent_path, name) = path
            .split()
            .ok_or_else(|| FsError::Invalid("cannot remove the root".to_string()))?;
        let parent = self.resolve(&parent_path)?;
        if !self.readable(user, &parent)? {
            return Err(FsError::NotFound);
        }
        if !self.can_write(user, &parent)? {
            return Err(FsError::Denied);
        }
        let node = self
            .store
            .child(parent.id, name)?
            .ok_or(FsError::NotFound)?;
        if !self.readable(user, &node)? {
            return Err(FsError::NotFound);
        }
        if !self.can_write(user, &node)? {
            return Err(FsError::Denied);
        }
        self.store.delete_node(node.id)?;
        self.store
            .audit(Some(user.id), "fs.rm", Some(&path.display()), now)?;
        Ok("removed".to_string())
    }

    pub fn chat(
        &self,
        user: &User,
        path: &str,
        request_id: [u8; 16],
        text: &str,
        now: i64,
    ) -> Result<String, FsError> {
        if text.len() > MAX_CONTENT_BYTES {
            return Err(FsError::TooLarge);
        }
        if text.contains('\n') || text.contains('\r') {
            return Err(FsError::Invalid("newline not allowed".to_string()));
        }
        let path = Path::parse(path)?;
        let folder = self.resolve(&path)?;
        if !self.readable(user, &folder)? {
            return Err(FsError::NotFound);
        }
        if folder.kind != NodeKind::Directory {
            return Err(FsError::Invalid("not a directory".to_string()));
        }
        if !self.can_write(user, &folder)? {
            return Err(FsError::Denied);
        }
        let inserted = self
            .store
            .add_chat(folder.id, user.id, request_id, text, now)?;
        if inserted {
            self.store
                .audit(Some(user.id), "fs.chat", Some(&path.display()), now)?;
        }
        Ok("posted".to_string())
    }

    pub fn history(
        &self,
        user: &User,
        path: &str,
        limit: u8,
        before: Option<i64>,
    ) -> Result<String, FsError> {
        let path = Path::parse(path)?;
        let folder = self.resolve(&path)?;
        if !self.readable(user, &folder)? {
            return Err(FsError::NotFound);
        }
        if folder.kind != NodeKind::Directory {
            return Err(FsError::Invalid("not a directory".to_string()));
        }
        if limit == 0 {
            return Ok(EMPTY_HISTORY.to_string());
        }
        let lines = self.store.history(folder.id, u32::from(limit), before)?;
        if lines.is_empty() {
            return Ok(EMPTY_HISTORY.to_string());
        }
        Ok(lines
            .iter()
            .map(|line| format!("[{}] {}: {}", line.created_at, line.display_name, line.body))
            .collect::<Vec<_>>()
            .join("\n"))
    }

    pub fn chmod(&self, user: &User, path: &str, mode: Mode, now: i64) -> Result<String, FsError> {
        let path = Path::parse(path)?;
        if path.is_root() {
            return Err(FsError::Invalid("cannot modify the root".to_string()));
        }
        let node = self.resolve(&path)?;
        if !self.readable(user, &node)? {
            return Err(FsError::NotFound);
        }
        if node.owner_id != user.id && !user.is_admin {
            return Err(FsError::Denied);
        }
        let visibility = match mode {
            Mode::Private => Visibility::Private,
            Mode::MembersRead => Visibility::MembersRead,
            Mode::MembersWrite => Visibility::MembersWrite,
        };
        self.store.update_visibility(node.id, visibility, now)?;
        self.store
            .audit(Some(user.id), "fs.chmod", Some(&path.display()), now)?;
        Ok("mode set".to_string())
    }

    pub fn grant(
        &self,
        user: &User,
        path: &str,
        target_id: i64,
        perm: Perm,
        now: i64,
    ) -> Result<String, FsError> {
        let path = Path::parse(path)?;
        if path.is_root() {
            return Err(FsError::Invalid("cannot modify the root".to_string()));
        }
        let node = self.manageable(user, &path)?;
        let target = self
            .store
            .user_by_id(target_id)?
            .ok_or_else(|| FsError::Invalid("unknown user".to_string()))?;
        let current = self.store.acl(node.id, target.id)?.unwrap_or(Acl::NONE);
        let next = match perm {
            Perm::Read => Acl {
                can_read: true,
                ..current
            },
            Perm::Write => Acl {
                can_write: true,
                ..current
            },
        };
        self.store
            .set_acl(node.id, target.id, next.can_read, next.can_write)?;
        self.store
            .audit(Some(user.id), "fs.grant", Some(&path.display()), now)?;
        Ok("granted".to_string())
    }

    pub fn revoke(
        &self,
        user: &User,
        path: &str,
        target_id: i64,
        perm: Perm,
        now: i64,
    ) -> Result<String, FsError> {
        let path = Path::parse(path)?;
        if path.is_root() {
            return Err(FsError::Invalid("cannot modify the root".to_string()));
        }
        let node = self.manageable(user, &path)?;
        let target = self
            .store
            .user_by_id(target_id)?
            .ok_or_else(|| FsError::Invalid("unknown user".to_string()))?;
        let current = self.store.acl(node.id, target.id)?.unwrap_or(Acl::NONE);
        let next = match perm {
            Perm::Read => Acl {
                can_read: false,
                ..current
            },
            Perm::Write => Acl {
                can_write: false,
                ..current
            },
        };
        if next.can_read || next.can_write {
            self.store
                .set_acl(node.id, target.id, next.can_read, next.can_write)?;
        } else {
            self.store.delete_acl(node.id, target.id)?;
        }
        self.store
            .audit(Some(user.id), "fs.revoke", Some(&path.display()), now)?;
        Ok("revoked".to_string())
    }

    fn manageable(&self, user: &User, path: &Path) -> Result<Node, FsError> {
        let node = self.resolve(path)?;
        if !self.readable(user, &node)? {
            return Err(FsError::NotFound);
        }
        if node.owner_id != user.id && !user.is_admin {
            return Err(FsError::Denied);
        }
        Ok(node)
    }

    fn resolve(&self, path: &Path) -> Result<Node, FsError> {
        let mut node = self.store.node(ROOT_ID)?.ok_or(FsError::NotFound)?;
        for component in &path.components {
            node = self
                .store
                .child(node.id, component)?
                .ok_or(FsError::NotFound)?;
        }
        Ok(node)
    }

    fn readable(&self, user: &User, node: &Node) -> Result<bool, FsError> {
        let mut current = Some(node.clone());
        while let Some(node) = current {
            if !self.can_read(user, &node)? {
                return Ok(false);
            }
            current = match node.parent_id {
                Some(parent) => self.store.node(parent)?,
                None => None,
            };
        }
        Ok(true)
    }

    fn writable(&self, user: &User, node: &Node) -> Result<bool, FsError> {
        if !self.readable(user, node)? {
            return Ok(false);
        }
        self.can_write(user, node)
    }

    fn can_read(&self, user: &User, node: &Node) -> Result<bool, FsError> {
        if user.is_admin || node.owner_id == user.id {
            return Ok(true);
        }
        if matches!(
            node.visibility,
            Visibility::MembersRead | Visibility::MembersWrite
        ) {
            return Ok(true);
        }
        Ok(self
            .store
            .acl(node.id, user.id)?
            .is_some_and(|acl| acl.can_read || acl.can_write))
    }

    fn can_write(&self, user: &User, node: &Node) -> Result<bool, FsError> {
        if node.id == ROOT_ID {
            return Ok(user.is_admin || node.owner_id == user.id);
        }
        if user.is_admin || node.owner_id == user.id || node.visibility == Visibility::MembersWrite
        {
            return Ok(true);
        }
        Ok(self
            .store
            .acl(node.id, user.id)?
            .is_some_and(|acl| acl.can_write))
    }
}

fn create_error(error: StoreError) -> FsError {
    match error {
        StoreError::Conflict => FsError::Exists,
        other => FsError::Store(other),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FsError {
    #[error("not found")]
    NotFound,
    #[error("permission denied")]
    Denied,
    #[error("file exists")]
    Exists,
    #[error("{0}")]
    Invalid(String),
    #[error("too large")]
    TooLarge,
    #[error(transparent)]
    Store(#[from] StoreError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::tempdir;

    struct Fixture {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
        store: Store,
        fs: Fs,
        admin: User,
        alice: User,
        bob: User,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempdir().unwrap();
            let path = dir.path().join("zatboard.db");
            let store = Store::open(&path).unwrap();
            let admin_id = store.create_user("u1admin", "admin", true, 1_000).unwrap();
            store.ensure_root(admin_id, 1_000).unwrap();
            let alice = user(&store, "u1alice", "alice");
            let bob = user(&store, "u1bob", "bob");
            let admin = store.user_by_id(admin_id).unwrap().unwrap();
            Self {
                _dir: dir,
                path,
                fs: Fs::new(store.clone()),
                store,
                admin,
                alice,
                bob,
            }
        }
    }

    fn user(store: &Store, reply: &str, name: &str) -> User {
        let id = store.create_user(reply, name, false, 1_000).unwrap();
        store.user_by_id(id).unwrap().unwrap()
    }

    #[test]
    fn a_member_reads_and_writes_the_board() {
        let fixture = Fixture::new();
        fixture
            .fs
            .mkdir(&fixture.alice, "/board/notes", 2_000)
            .unwrap();
        fixture
            .fs
            .chmod(&fixture.alice, "/board/notes", Mode::MembersWrite, 2_001)
            .unwrap();
        fixture
            .fs
            .write(&fixture.alice, "/board/notes/first", "hello", false, 2_002)
            .unwrap();
        fixture
            .fs
            .chmod(
                &fixture.alice,
                "/board/notes/first",
                Mode::MembersRead,
                2_003,
            )
            .unwrap();
        fixture
            .fs
            .write(&fixture.bob, "/board/notes/second", "world", false, 2_004)
            .unwrap();
        assert_eq!(
            fixture.fs.ls(&fixture.bob, "/board/notes").unwrap(),
            "first\nsecond"
        );
        assert_eq!(
            fixture.fs.cat(&fixture.bob, "/board/notes/first").unwrap(),
            "hello"
        );
        assert_eq!(fixture.fs.ls(&fixture.alice, "/board").unwrap(), "notes/");
    }

    #[test]
    fn a_private_subtree_is_not_readable_by_another_member() {
        let fixture = Fixture::new();
        fixture
            .fs
            .mkdir(&fixture.alice, "/board/secret", 2_000)
            .unwrap();
        fixture
            .fs
            .write(&fixture.alice, "/board/secret/note", "hidden", false, 2_001)
            .unwrap();
        fixture
            .fs
            .chmod(
                &fixture.alice,
                "/board/secret/note",
                Mode::MembersRead,
                2_002,
            )
            .unwrap();

        assert!(matches!(
            fixture.fs.ls(&fixture.bob, "/board/secret"),
            Err(FsError::NotFound)
        ));
        assert!(matches!(
            fixture.fs.cat(&fixture.bob, "/board/secret/note"),
            Err(FsError::NotFound)
        ));
        assert!(matches!(
            fixture.fs.rm(&fixture.bob, "/board/secret", 2_003),
            Err(FsError::NotFound)
        ));
    }

    #[test]
    fn ls_hides_children_the_reader_cannot_read() {
        let fixture = Fixture::new();
        fixture
            .fs
            .write(&fixture.alice, "/board/public-note", "hello", false, 2_000)
            .unwrap();
        fixture
            .fs
            .chmod(
                &fixture.alice,
                "/board/public-note",
                Mode::MembersRead,
                2_001,
            )
            .unwrap();
        fixture
            .fs
            .mkdir(&fixture.alice, "/board/secret", 2_002)
            .unwrap();

        assert_eq!(
            fixture.fs.ls(&fixture.bob, "/board").unwrap(),
            "public-note"
        );
        assert_eq!(
            fixture.fs.ls(&fixture.alice, "/board").unwrap(),
            "public-note\nsecret/"
        );
    }

    #[test]
    fn a_silent_overwrite_is_refused_unless_forced() {
        let fixture = Fixture::new();
        fixture
            .fs
            .write(&fixture.alice, "/board/note", "one", false, 2_000)
            .unwrap();
        assert!(matches!(
            fixture
                .fs
                .write(&fixture.alice, "/board/note", "two", false, 2_001),
            Err(FsError::Exists)
        ));
        assert_eq!(
            fixture.fs.cat(&fixture.alice, "/board/note").unwrap(),
            "one"
        );

        fixture
            .fs
            .write(&fixture.alice, "/board/note", "two", true, 2_002)
            .unwrap();
        assert_eq!(
            fixture.fs.cat(&fixture.alice, "/board/note").unwrap(),
            "two"
        );
    }

    #[test]
    fn a_delete_persists_across_reopen() {
        let fixture = Fixture::new();
        fixture
            .fs
            .write(&fixture.alice, "/board/note", "hello", false, 2_000)
            .unwrap();
        fixture.fs.rm(&fixture.alice, "/board/note", 2_001).unwrap();
        drop(fixture.fs);
        drop(fixture.store);

        let store = Store::open(&fixture.path).unwrap();
        let board = store.child(ROOT_ID, "board").unwrap().unwrap();
        assert!(store.children(board.id).unwrap().is_empty());
    }

    #[test]
    fn grant_and_revoke_change_access() {
        let fixture = Fixture::new();
        fixture
            .fs
            .mkdir(&fixture.alice, "/board/secret", 2_000)
            .unwrap();
        fixture
            .fs
            .write(&fixture.alice, "/board/secret/note", "hello", false, 2_001)
            .unwrap();
        fixture
            .fs
            .chmod(&fixture.alice, "/board/secret", Mode::MembersRead, 2_002)
            .unwrap();
        assert!(matches!(
            fixture.fs.cat(&fixture.bob, "/board/secret/note"),
            Err(FsError::NotFound)
        ));

        fixture
            .fs
            .grant(
                &fixture.alice,
                "/board/secret/note",
                fixture.bob.id,
                Perm::Read,
                2_003,
            )
            .unwrap();
        assert_eq!(
            fixture.fs.cat(&fixture.bob, "/board/secret/note").unwrap(),
            "hello"
        );

        fixture
            .fs
            .revoke(
                &fixture.alice,
                "/board/secret/note",
                fixture.bob.id,
                Perm::Read,
                2_004,
            )
            .unwrap();
        assert!(matches!(
            fixture.fs.cat(&fixture.bob, "/board/secret/note"),
            Err(FsError::NotFound)
        ));
    }

    #[test]
    fn a_write_grant_allows_content_updates() {
        let fixture = Fixture::new();
        fixture
            .fs
            .write(&fixture.alice, "/board/note", "one", false, 2_000)
            .unwrap();
        fixture
            .fs
            .grant(
                &fixture.alice,
                "/board/note",
                fixture.bob.id,
                Perm::Write,
                2_001,
            )
            .unwrap();
        fixture
            .fs
            .write(&fixture.bob, "/board/note", "two", true, 2_002)
            .unwrap();
        assert_eq!(
            fixture.fs.cat(&fixture.alice, "/board/note").unwrap(),
            "two"
        );
    }

    #[test]
    fn only_the_owner_or_admin_manages_a_node() {
        let fixture = Fixture::new();
        fixture
            .fs
            .mkdir(&fixture.alice, "/board/secret", 2_000)
            .unwrap();
        assert!(matches!(
            fixture
                .fs
                .chmod(&fixture.bob, "/board/secret", Mode::MembersRead, 2_001),
            Err(FsError::NotFound)
        ));
        fixture
            .fs
            .chmod(&fixture.alice, "/board/secret", Mode::MembersRead, 2_002)
            .unwrap();
        assert!(matches!(
            fixture
                .fs
                .chmod(&fixture.bob, "/board/secret", Mode::MembersWrite, 2_003),
            Err(FsError::Denied)
        ));
        fixture
            .fs
            .chmod(&fixture.admin, "/board/secret", Mode::MembersRead, 2_004)
            .unwrap();
        assert_eq!(
            fixture.fs.ls(&fixture.bob, "/board/secret").unwrap(),
            EMPTY_DIRECTORY
        );
    }

    #[test]
    fn path_limits_reject_invalid_input() {
        for input in [
            "board",
            "",
            "/board/./note",
            "/board/../note",
            "/board//note",
            "/board/",
            "/board/note\0",
            "/a/b/c/d/e/f/g",
            "/board/bad\nname",
            "/board/bad name",
            "/board/é",
        ] {
            assert!(
                matches!(Path::parse(input), Err(FsError::Invalid(_))),
                "{input}"
            );
        }
        assert!(Path::parse("/board/good-name_1.txt").is_ok());
        assert!(matches!(
            Path::parse(&format!("/board/{}", "a".repeat(MAX_NAME_BYTES + 1))),
            Err(FsError::Invalid(_))
        ));
        assert!(matches!(
            Path::parse(&format!("/board/{}", "a".repeat(MAX_PATH_BYTES))),
            Err(FsError::Invalid(_))
        ));
        assert_eq!(Path::parse("/").unwrap().display(), "/");
        assert!(Path::parse("/").unwrap().is_root());
        assert_eq!(
            Path::parse("/a/b/c/d/e/f").unwrap().display(),
            "/a/b/c/d/e/f"
        );
    }

    #[test]
    fn oversized_content_is_refused() {
        let fixture = Fixture::new();
        assert!(matches!(
            fixture.fs.write(
                &fixture.alice,
                "/board/note",
                &"a".repeat(MAX_CONTENT_BYTES + 1),
                false,
                2_000
            ),
            Err(FsError::TooLarge)
        ));
    }

    #[test]
    fn every_mutation_writes_an_audit_row() {
        let fixture = Fixture::new();
        fixture
            .fs
            .mkdir(&fixture.alice, "/board/notes", 2_000)
            .unwrap();
        fixture
            .fs
            .write(&fixture.alice, "/board/notes/one", "hello", false, 2_001)
            .unwrap();

        fixture
            .fs
            .rm(&fixture.alice, "/board/notes/one", 2_002)
            .unwrap();
        fixture
            .fs
            .chmod(&fixture.alice, "/board/notes", Mode::MembersRead, 2_003)
            .unwrap();
        fixture
            .fs
            .grant(
                &fixture.alice,
                "/board/notes",
                fixture.bob.id,
                Perm::Read,
                2_004,
            )
            .unwrap();
        fixture
            .fs
            .revoke(
                &fixture.alice,
                "/board/notes",
                fixture.bob.id,
                Perm::Read,
                2_005,
            )
            .unwrap();

        let connection = Connection::open(&fixture.path).unwrap();
        let actions: Vec<String> = connection
            .prepare("SELECT action FROM audit ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            actions,
            vec![
                "fs.mkdir",
                "fs.write",
                "fs.rm",
                "fs.chmod",
                "fs.grant",
                "fs.revoke"
            ]
        );
    }

    #[test]
    fn mkdir_rejects_an_existing_child() {
        let fixture = Fixture::new();
        fixture
            .fs
            .mkdir(&fixture.alice, "/board/dup", 2_000)
            .unwrap();
        assert!(matches!(
            fixture.fs.mkdir(&fixture.alice, "/board/dup", 2_001),
            Err(FsError::Exists)
        ));
    }

    #[test]
    fn the_root_cannot_be_reconfigured_or_written_by_members() {
        let fixture = Fixture::new();
        assert!(matches!(
            fixture
                .fs
                .chmod(&fixture.admin, "/", Mode::MembersWrite, 2_000),
            Err(FsError::Invalid(_))
        ));
        assert!(matches!(
            fixture
                .fs
                .grant(&fixture.admin, "/", fixture.alice.id, Perm::Write, 2_001),
            Err(FsError::Invalid(_))
        ));
        assert!(matches!(
            fixture
                .fs
                .revoke(&fixture.admin, "/", fixture.alice.id, Perm::Write, 2_002),
            Err(FsError::Invalid(_))
        ));

        fixture
            .store
            .update_visibility(ROOT_ID, Visibility::MembersWrite, 2_003)
            .unwrap();
        assert!(matches!(
            fixture.fs.mkdir(&fixture.alice, "/evil", 2_004),
            Err(FsError::Denied)
        ));
        assert!(matches!(
            fixture.fs.rm(&fixture.alice, "/board", 2_005),
            Err(FsError::Denied)
        ));
        assert_eq!(fixture.fs.ls(&fixture.alice, "/").unwrap(), "board/");
    }

    #[test]
    fn forbidden_mutations_look_like_missing_paths() {
        let fixture = Fixture::new();
        fixture
            .fs
            .mkdir(&fixture.alice, "/board/private", 2_000)
            .unwrap();
        for path in ["/board/private/x", "/board/missing/x"] {
            assert!(matches!(
                fixture.fs.mkdir(&fixture.bob, path, 2_001),
                Err(FsError::NotFound)
            ));
            assert!(matches!(
                fixture.fs.write(&fixture.bob, path, "x", false, 2_002),
                Err(FsError::NotFound)
            ));
        }
        assert!(matches!(
            fixture.fs.rm(&fixture.bob, "/board/private", 2_003),
            Err(FsError::NotFound)
        ));
    }

    fn check(
        fixture: &Fixture,
        path: &str,
        admin: (bool, bool),
        alice: (bool, bool),
        bob: (bool, bool),
    ) {
        let node = fixture.fs.resolve(&Path::parse(path).unwrap()).unwrap();
        for (user, expected) in [
            (&fixture.admin, admin),
            (&fixture.alice, alice),
            (&fixture.bob, bob),
        ] {
            assert_eq!(
                fixture.fs.readable(user, &node).unwrap(),
                expected.0,
                "{path} read"
            );
            assert_eq!(
                fixture.fs.writable(user, &node).unwrap(),
                expected.1,
                "{path} write"
            );
        }
    }

    #[test]
    fn acl_matrix_matches_the_model() {
        let fixture = Fixture::new();
        fixture
            .fs
            .mkdir(&fixture.alice, "/board/alice-private", 2_000)
            .unwrap();
        fixture
            .fs
            .write(
                &fixture.alice,
                "/board/alice-private/public",
                "p",
                false,
                2_001,
            )
            .unwrap();
        fixture
            .fs
            .chmod(
                &fixture.alice,
                "/board/alice-private/public",
                Mode::MembersRead,
                2_002,
            )
            .unwrap();
        fixture
            .fs
            .mkdir(&fixture.alice, "/board/shared", 2_003)
            .unwrap();
        fixture
            .fs
            .chmod(&fixture.alice, "/board/shared", Mode::MembersRead, 2_004)
            .unwrap();
        fixture
            .fs
            .write(&fixture.alice, "/board/shared/file", "f", false, 2_005)
            .unwrap();
        fixture
            .fs
            .chmod(
                &fixture.alice,
                "/board/shared/file",
                Mode::MembersWrite,
                2_006,
            )
            .unwrap();

        check(&fixture, "/", (true, true), (true, false), (true, false));
        check(&fixture, "/board", (true, true), (true, true), (true, true));
        check(
            &fixture,
            "/board/alice-private",
            (true, true),
            (true, true),
            (false, false),
        );
        check(
            &fixture,
            "/board/alice-private/public",
            (true, true),
            (true, true),
            (false, false),
        );
        check(
            &fixture,
            "/board/shared",
            (true, true),
            (true, true),
            (true, false),
        );
        check(
            &fixture,
            "/board/shared/file",
            (true, true),
            (true, true),
            (true, true),
        );

        fixture
            .fs
            .grant(
                &fixture.alice,
                "/board/alice-private",
                fixture.bob.id,
                Perm::Read,
                2_007,
            )
            .unwrap();
        check(
            &fixture,
            "/board/alice-private",
            (true, true),
            (true, true),
            (true, false),
        );
        check(
            &fixture,
            "/board/alice-private/public",
            (true, true),
            (true, true),
            (true, false),
        );
        fixture
            .fs
            .revoke(
                &fixture.alice,
                "/board/alice-private",
                fixture.bob.id,
                Perm::Read,
                2_008,
            )
            .unwrap();
        check(
            &fixture,
            "/board/alice-private/public",
            (true, true),
            (true, true),
            (false, false),
        );
    }

    #[test]
    fn concurrent_mkdir_under_board_keeps_every_node() {
        let fixture = Fixture::new();
        std::thread::scope(|scope| {
            for index in 0..8 {
                let fs = fixture.fs.clone();
                let user = fixture.alice.clone();
                scope.spawn(move || {
                    fs.mkdir(&user, &format!("/board/t{index}"), 3_000).unwrap();
                });
            }
        });
        let listing = fixture.fs.ls(&fixture.alice, "/board").unwrap();
        for index in 0..8 {
            assert!(listing.contains(&format!("t{index}/")), "{listing}");
        }
    }

    #[test]
    fn concurrent_write_to_the_same_path_has_one_winner() {
        let fixture = Fixture::new();
        let successes = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for index in 0..8 {
                let fs = fixture.fs.clone();
                let user = fixture.alice.clone();
                let successes = &successes;
                scope.spawn(move || {
                    match fs.write(&user, "/board/race", &format!("v{index}"), false, 4_000) {
                        Ok(_) => {
                            successes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        Err(FsError::Exists) => {}
                        Err(other) => panic!("unexpected error: {other:?}"),
                    }
                });
            }
        });
        assert_eq!(successes.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
