//! Extended attributes use the existing v1 table and follow the inode.
use crate::{node_stat, sql};
use fs_core::{Error, Node, Result};
use rusqlite::{Connection, OptionalExtension, params};

mod host;
pub(crate) use host::{export_to_host, import_from_host};

pub const XATTR_LIMIT: usize = 65_536;

#[derive(Clone, Copy)]
pub enum XattrNamespace {
    LinuxUser,
    Darwin,
}

impl XattrNamespace {
    fn accepts(self, name: &[u8]) -> bool {
        if name.starts_with(b"user.") {
            return name.len() > b"user.".len();
        }
        match self {
            Self::LinuxUser => false,
            Self::Darwin => {
                if name.starts_with(b"com.apple.") {
                    // Store ordinary Finder metadata without implementing OS
                    // security labels, ACLs or compressed-file semantics.
                    return matches!(
                        name,
                        b"com.apple.FinderInfo"
                            | b"com.apple.ResourceFork"
                            | b"com.apple.TextEncoding"
                    ) || name.starts_with(b"com.apple.metadata:");
                }
                ![b"security.".as_slice(), b"system.", b"trusted."]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            }
        }
    }

    pub(crate) fn validate(self, name: &[u8]) -> Result<()> {
        if name.is_empty() || name.len() > 255 || name.contains(&0) {
            return Err(Error::Invalid);
        }
        if !self.accepts(name) {
            return Err(Error::Unsupported);
        }
        Ok(())
    }
}

pub enum XattrChange<'a> {
    Set(&'a [u8]),
    Create(&'a [u8]),
    Replace(&'a [u8]),
    Remove,
}

pub(crate) fn names(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|&byte| byte == 0)
        .filter(|name| !name.is_empty())
}

pub(crate) fn get(
    db: &Connection,
    node: Node,
    namespace: XattrNamespace,
    name: &[u8],
    include_unlinked: bool,
) -> Result<Vec<u8>> {
    namespace.validate(name)?;
    check_access(db, node, 0o400, include_unlinked)?;
    let value: Option<Option<Vec<u8>>> = sql(db.query_row(
        "SELECT CASE WHEN length(value)<=?3 THEN value END FROM xattrs WHERE node=?1 AND name=?2",
        params![node.id, name, XATTR_LIMIT],
        |row| row.get(0),
    ).optional())?;
    value.ok_or(Error::NoAttribute)?.ok_or(Error::TooLarge)
}

/// Names are zero-delimited and sorted by stored bytes.
pub(crate) fn list(
    db: &Connection,
    node: Node,
    namespace: XattrNamespace,
    include_unlinked: bool,
) -> Result<Vec<u8>> {
    list_checked(db, node, namespace, include_unlinked, &|| Ok(()))
}

pub(crate) fn list_checked(
    db: &Connection,
    node: Node,
    namespace: XattrNamespace,
    include_unlinked: bool,
    check: &dyn Fn() -> Result<()>,
) -> Result<Vec<u8>> {
    check()?;
    check_access(db, node, 0o400, include_unlinked)?;
    let mut query = sql(db.prepare_cached(
        "SELECT name FROM xattrs WHERE node=? AND length(name) BETWEEN 1 AND 255 ORDER BY name",
    ))?;
    let mut rows = sql(query.query([node.id]))?;
    let mut bytes = Vec::new();
    while let Some(row) = sql(rows.next())? {
        check()?;
        let name_ref = sql(row.get_ref(0))?;
        let name = name_ref.as_blob().map_err(|_| Error::Io)?;
        if namespace.validate(name).is_ok() {
            if bytes.len() + name.len() + 1 > XATTR_LIMIT {
                return Err(Error::TooLarge);
            }
            bytes.extend_from_slice(name);
            bytes.push(0);
        }
    }
    check()?;
    Ok(bytes)
}

pub(crate) fn apply(
    db: &Connection,
    node: Node,
    namespace: XattrNamespace,
    name: &[u8],
    change: XattrChange<'_>,
) -> Result<()> {
    namespace.validate(name)?;
    check_access(db, node, 0o200, true)?;
    let value = match change {
        XattrChange::Set(value) | XattrChange::Create(value) | XattrChange::Replace(value) => value,
        XattrChange::Remove => {
            let count = sql(db.execute(
                "DELETE FROM xattrs WHERE node=? AND name=?",
                params![node.id, name],
            ))?;
            if count == 0 {
                return Err(Error::NoAttribute);
            }
            return Ok(());
        }
    };
    if value.len() > XATTR_LIMIT {
        return Err(Error::TooLarge);
    }
    let exists: bool = sql(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM xattrs WHERE node=? AND name=?)",
        params![node.id, name],
        |row| row.get(0),
    ))?;
    if exists {
        if matches!(change, XattrChange::Create(_)) {
            return Err(Error::Exists);
        }
        sql(db.execute(
            "UPDATE xattrs SET value=?3 WHERE node=?1 AND name=?2",
            params![node.id, name, value],
        ))?;
    } else {
        if matches!(change, XattrChange::Replace(_)) {
            return Err(Error::NoAttribute);
        }
        let name_bytes: u64 = sql(db.query_row(
            "SELECT coalesce(sum(length(name)+1),0) FROM xattrs WHERE node=?",
            [node.id],
            |row| row.get(0),
        ))?;
        if name_bytes.saturating_add((name.len() + 1) as u64) > XATTR_LIMIT as u64 {
            return Err(Error::TooLarge);
        }
        sql(db.execute(
            "INSERT INTO xattrs(node,name,value) VALUES(?,?,?)",
            params![node.id, name, value],
        ))?;
    }
    Ok(())
}

fn check_access(db: &Connection, node: Node, mode: u32, include_unlinked: bool) -> Result<()> {
    if node_stat(db, node, include_unlinked)?.mode & mode != mode {
        return Err(Error::Denied);
    }
    Ok(())
}
