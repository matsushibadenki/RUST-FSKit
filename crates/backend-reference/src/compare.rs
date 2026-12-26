//! Compare the visible contents of two checkpointed reference volumes.
use super::{CHUNK, ORDERED_CHUNKS, OperationControl, Reference, XattrNamespace, sql, xattr};
use fs_core::{Entry, Error, Kind, Node, PAGE, Result, Snapshot, Stat, name_key};
use std::{cmp::Ordering, io::Write, iter, vec};

struct Directory<'a> {
    volume: &'a Reference,
    parent: Node,
    cookie: u64,
    entries: vec::IntoIter<Entry>,
    loaded_last: bool,
    current: Option<(Vec<u8>, Entry)>,
}

impl<'a> Directory<'a> {
    fn new(volume: &'a Reference, directory: Stat) -> Result<Self> {
        if directory.mode & 0o500 != 0o500 {
            return Err(Error::Denied);
        }
        let mut listing = Self {
            volume,
            parent: directory.node,
            cookie: 0,
            entries: Vec::new().into_iter(),
            loaded_last: false,
            current: None,
        };
        listing.advance()?;
        Ok(listing)
    }

    fn advance(&mut self) -> Result<()> {
        if self.entries.len() == 0 && !self.loaded_last {
            let entries = self.volume.list(self.parent, self.cookie, PAGE)?;
            self.loaded_last = entries.len() < PAGE;
            self.entries = entries.into_iter();
        }
        self.current = if let Some(entry) = self.entries.next() {
            self.cookie = entry.stat.node.id;
            Some((name_key(&entry.name)?, entry))
        } else {
            None
        };
        Ok(())
    }

    fn name(&self) -> Option<&[u8]> {
        self.current.as_ref().map(|(key, _)| key.as_slice())
    }

    fn consume(&mut self) -> Result<Entry> {
        let (_, entry) = self.current.take().ok_or(Error::Io)?;
        self.advance()?;
        Ok(entry)
    }
}

struct DirectoryPair<'a> {
    path_length: usize,
    left: Directory<'a>,
    right: Directory<'a>,
}

/// Report differences in deterministic directory order. File sizes and bytes
/// are always compared. Metadata additionally checks mode, atime, mtime and
/// extended attributes visible in the Darwin namespace (including user.*).
/// Returns true if at least one difference was reported.
pub fn compare(
    left: &Reference,
    right: &Reference,
    metadata: bool,
    out: impl Write,
) -> Result<bool> {
    compare_at(left, right, b".", metadata, out)
}

/// Compare subtrees at the same relative directory path, including their root metadata.
pub fn compare_at(
    left: &Reference,
    right: &Reference,
    path: &[u8],
    metadata: bool,
    out: impl Write,
) -> Result<bool> {
    compare_at_controlled(
        left,
        right,
        path,
        metadata,
        out,
        &OperationControl::default(),
    )
}

pub fn compare_at_controlled(
    left: &Reference,
    right: &Reference,
    path: &[u8],
    metadata: bool,
    out: impl Write,
    control: &OperationControl,
) -> Result<bool> {
    let root_left = left.directory_at(path, control)?;
    let root_right = right.directory_at(path, control)?;
    let mut report = Report {
        out,
        different: false,
        control,
    };
    if metadata {
        compare_metadata(left, root_left, right, root_right, "/", &mut report)?;
    }
    let mut path = String::from("/");
    let mut stack = vec![DirectoryPair {
        path_length: path.len(),
        left: Directory::new(left, root_left)?,
        right: Directory::new(right, root_right)?,
    }];

    while let Some(directory) = stack.last_mut() {
        control.check()?;
        path.truncate(directory.path_length);
        let order = match (directory.left.name(), directory.right.name()) {
            (None, None) => {
                stack.pop();
                continue;
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(left), Some(right)) => left.cmp(right),
        };
        match order {
            Ordering::Less => {
                push_name(&mut path, &directory.left.consume()?.name)?;
                report.line("only-left", &path, "")?;
            }
            Ordering::Greater => {
                push_name(&mut path, &directory.right.consume()?.name)?;
                report.line("only-right", &path, "")?;
            }
            Ordering::Equal => {
                let a = directory.left.consume()?;
                let b = directory.right.consume()?;
                push_name(&mut path, &a.name)?;
                if a.name != b.name {
                    let spelling = std::str::from_utf8(&b.name).map_err(|_| Error::Io)?;
                    report.line("spelling", &path, format_args!("{spelling:?}"))?;
                }
                if a.stat.kind != b.stat.kind {
                    report.line(
                        "kind",
                        &path,
                        format_args!("{:?}\t{:?}", a.stat.kind, b.stat.kind),
                    )?;
                    continue;
                }
                if metadata {
                    compare_metadata(left, a.stat, right, b.stat, &path, &mut report)?;
                }
                if a.stat.kind == Kind::Directory {
                    stack.push(DirectoryPair {
                        path_length: path.len(),
                        left: Directory::new(left, a.stat)?,
                        right: Directory::new(right, b.stat)?,
                    });
                } else if a.stat.size != b.stat.size {
                    report.line(
                        "size",
                        &path,
                        format_args!("{}\t{}", a.stat.size, b.stat.size),
                    )?;
                } else if let Some(offset) = first_difference(left, a.stat, right, b.stat, control)?
                {
                    report.line("content", &path, offset)?;
                }
            }
        }
    }
    control.check()?;
    report.out.flush().map_err(|_| report.output_error())?;
    Ok(report.different)
}

fn push_name(path: &mut String, name: &[u8]) -> Result<()> {
    if path.len() > 1 {
        path.push('/');
    }
    path.push_str(std::str::from_utf8(name).map_err(|_| Error::Io)?);
    Ok(())
}

struct Report<'a, W> {
    out: W,
    different: bool,
    control: &'a OperationControl,
}

impl<W: Write> Report<'_, W> {
    fn line(&mut self, kind: &str, path: &str, detail: impl std::fmt::Display) -> Result<()> {
        self.control.check()?;
        self.different = true;
        writeln!(self.out, "{kind}\t{path:?}\t{detail}").map_err(|_| self.output_error())
    }

    fn output_error(&self) -> Error {
        self.control.check().err().unwrap_or(Error::Io)
    }
}

fn compare_metadata(
    left: &Reference,
    a: Stat,
    right: &Reference,
    b: Stat,
    path: &str,
    report: &mut Report<'_, impl Write>,
) -> Result<()> {
    if a.mode != b.mode {
        report.line("mode", path, format_args!("{:03o}\t{:03o}", a.mode, b.mode))?;
    }
    if a.atime_ns != b.atime_ns {
        report.line(
            "atime_ns",
            path,
            format_args!("{}\t{}", a.atime_ns, b.atime_ns),
        )?;
    }
    if a.mtime_ns != b.mtime_ns {
        report.line(
            "mtime_ns",
            path,
            format_args!("{}\t{}", a.mtime_ns, b.mtime_ns),
        )?;
    }
    let namespace = XattrNamespace::Darwin;
    let left_names = left.list_xattrs(a.node, namespace)?;
    let right_names = right.list_xattrs(b.node, namespace)?;
    let mut a_names = xattr::names(&left_names).peekable();
    let mut b_names = xattr::names(&right_names).peekable();
    loop {
        report.control.check()?;
        match (a_names.peek(), b_names.peek()) {
            (Some(&name), Some(&other)) if name == other => {
                if left.get_xattr(a.node, namespace, name)?
                    != right.get_xattr(b.node, namespace, name)?
                {
                    report.line("xattr-value", path, name.escape_ascii())?;
                }
                a_names.next();
                b_names.next();
            }
            (Some(&name), other) if other.is_none_or(|&other| name < other) => {
                report.line("xattr-only-left", path, name.escape_ascii())?;
                a_names.next();
            }
            (_, Some(&name)) => {
                report.line("xattr-only-right", path, name.escape_ascii())?;
                b_names.next();
            }
            _ => break,
        }
    }
    Ok(())
}

fn chunk(rows: &mut rusqlite::Rows<'_>) -> Result<Option<(u64, Vec<u8>)>> {
    sql(sql(rows.next())?
        .map(|row| Ok((row.get(0)?, row.get(1)?)))
        .transpose())
}

fn first_difference(
    left: &Reference,
    a: Stat,
    right: &Reference,
    b: Stat,
    control: &OperationControl,
) -> Result<Option<u64>> {
    if a.mode & 0o400 == 0 || b.mode & 0o400 == 0 {
        return Err(Error::Denied);
    }
    let mut left_query = sql(left.db.prepare_cached(ORDERED_CHUNKS))?;
    let mut right_query = sql(right.db.prepare_cached(ORDERED_CHUNKS))?;
    let mut left_rows = sql(left_query.query([a.node.id]))?;
    let mut right_rows = sql(right_query.query([b.node.id]))?;
    let mut l = chunk(&mut left_rows)?;
    let mut r = chunk(&mut right_rows)?;
    while l.is_some() || r.is_some() {
        control.check()?;
        // Holes, including a short stored chunk's tail, consist of zero bytes.
        let index = l
            .iter()
            .chain(&r)
            .map(|(index, _)| *index)
            .min()
            .ok_or(Error::Io)?;
        let take_l = l.as_ref().is_some_and(|(start, _)| *start == index);
        let take_r = r.as_ref().is_some_and(|(start, _)| *start == index);
        let a = l
            .as_ref()
            .filter(|_| take_l)
            .map_or(&[][..], |(_, data)| data);
        let b = r
            .as_ref()
            .filter(|_| take_r)
            .map_or(&[][..], |(_, data)| data);
        if let Some(byte) = a
            .iter()
            .copied()
            .chain(iter::repeat(0))
            .zip(b.iter().copied().chain(iter::repeat(0)))
            .take(a.len().max(b.len()))
            .position(|(a, b)| a != b)
        {
            return Ok(Some(index * CHUNK + byte as u64));
        }
        if take_l {
            l = chunk(&mut left_rows)?;
        }
        if take_r {
            r = chunk(&mut right_rows)?;
        }
    }
    Ok(None)
}
