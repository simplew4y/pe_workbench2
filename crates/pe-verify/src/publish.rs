use crate::{review_packet::AuditVerdict, VerifyReport};
use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, Mode, OFlags, RenameFlags},
    io::Errno,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Component, Path},
    sync::atomic::{AtomicU64, Ordering},
};
#[derive(Debug, Serialize)]
pub struct PublishReceipt {
    pub path: String,
    pub sha256: String,
    pub bytes: usize,
}
pub fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn denied(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, reason)
}
fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}
fn directory(parent: &OwnedFd, name: &std::ffi::OsStr) -> io::Result<OwnedFd> {
    match fs::mkdirat(parent, name, Mode::RWXU) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(e) => return Err(e.into()),
    }
    Ok(fs::openat(parent, name, dir_flags(), Mode::empty())?)
}
pub fn publish_report(
    root: &Path,
    relative: &str,
    body: &str,
    l0: &VerifyReport,
    verdict: &AuditVerdict,
) -> io::Result<PublishReceipt> {
    if !l0.blocking_issues.is_empty()
        || l0.over_limit_by > 0
        || l0.draft_sha256 != hash(body.as_bytes())
        || *verdict != AuditVerdict::Approved
        || body.trim().is_empty()
    {
        return Err(denied("报告尚未通过本地核验与独立审校"));
    }
    write_markdown(root, relative, body)
}

/// Never label a partial review as approval. Bind the marked file to the
/// current checked text and retain all filesystem checks of a final export.
pub fn save_review_draft(
    root: &Path,
    relative: &str,
    body: &str,
    checked: &VerifyReport,
) -> io::Result<PublishReceipt> {
    if checked.draft_sha256 != hash(body.as_bytes())
        || !crate::readable_body(body)
        || checked.blocking_issues.iter().any(|issue| {
            matches!(
                issue.code,
                crate::Code::InternalMetaLeak | crate::Code::EmptyDraft
            )
        })
    {
        return Err(denied("报告草稿正文无效"));
    }
    let marked = format!("> **待核验草稿**\n> 本文尚未通过全部核验。请结合会话中的审校提示，核对关键数字、引用和结论后再使用。\n\n{body}");
    write_markdown(root, relative, &marked)
}

fn write_markdown(root: &Path, relative: &str, body: &str) -> io::Result<PublishReceipt> {
    let path = Path::new(relative);
    if relative.contains('\\')
        || path.extension().is_none_or(|x| x != "md")
        || relative
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
    {
        return Err(denied("需要 exports/ 以内的 Markdown 路径"));
    }
    let mut parts = path.components();
    if parts.next() != Some(Component::Normal("exports".as_ref())) {
        return Err(denied("需要 exports/ 路径"));
    }
    let Some(Component::Normal(name)) = parts.next_back() else {
        return Err(denied("缺少文件名"));
    };
    let root = fs::open(root, dir_flags(), Mode::empty())?;
    let mut dir = directory(&root, "exports".as_ref())?;
    for p in parts {
        let Component::Normal(s) = p else {
            return Err(denied("无效子目录"));
        };
        dir = directory(&dir, s)?;
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let (tmp, fd) = loop {
        let tmp = format!(
            ".pe-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        match fs::openat(
            &dir,
            tmp.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        ) {
            Ok(fd) => break (tmp, fd),
            Err(Errno::EXIST) => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let write = (|| -> io::Result<()> {
        let mut writer = File::from(fd);
        writer.write_all(body.as_bytes())?;
        writer.sync_all()?;
        fs::renameat_with(&dir, tmp.as_str(), &dir, name, RenameFlags::NOREPLACE)?;
        Ok(())
    })();
    if let Err(e) = write {
        let _ = fs::unlinkat(&dir, tmp.as_str(), AtFlags::empty());
        return Err(e);
    }
    fs::fsync(&dir)?;
    let mut bytes = Vec::new();
    File::from(fs::openat(
        &dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
    .read_to_end(&mut bytes)?;
    let sha256 = hash(&bytes);
    if bytes != body.as_bytes() || sha256 != hash(body.as_bytes()) {
        return Err(io::Error::other("磁盘回读与写入的正文不一致"));
    }
    Ok(PublishReceipt {
        path: relative.into(),
        sha256,
        bytes: bytes.len(),
    })
}
