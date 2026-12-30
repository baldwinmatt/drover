//! Read only the process identity and controlling-terminal metadata needed to
//! associate a native MCP client with the current foreground CLI. No argv,
//! environment, terminal text, credentials or transcript is inspected.
#[cfg(target_os = "linux")]
use anyhow::Context;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

const MAX_GROUP_PROCESSES: usize = 256;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub parent: u32,
    pub started: [u64; 2],
    pub group: u32,
    pub terminal: u64,
    pub executable: String,
    pub uid: u32,
    pub image: ImageIdentity,
}
/// Identity of the actual mapped executable, rather than the file currently
/// found at its pathname. Mapping address also changes across ordinary exec.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct ImageIdentity {
    pub device: u64,
    pub inode: u64,
    pub address: u64,
    pub modified: [i64; 2],
    pub changed: [i64; 2],
    pub size: u64,
}
impl ImageIdentity {
    pub fn same_file(&self, other: &Self) -> bool {
        self.device == other.device
            && self.inode == other.inode
            && self.modified == other.modified
            && self.changed == other.changed
            && self.size == other.size
    }
}
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub identity: ProcessIdentity,
    pub foreground_group: u32,
}
impl ProcessIdentity {
    pub fn read(pid: u32) -> Result<Self> {
        Ok(snapshot(pid)?.identity)
    }
    pub fn current() -> Result<Self> {
        Self::read(std::process::id())
    }
    pub fn native_kind(&self) -> Option<&'static str> {
        let path = Path::new(&self.executable);
        // Claude's native installer executes versions/<version> directly, even
        // though its process name and clientInfo identify Claude Code. Any build
        // of Claude Code is recognised as that CLI; whether its version is
        // trusted is decided from the version it reports.
        if crate::run_controls::is_claude_build_name(path.file_name()?.to_str()?)
            && path.parent()?.file_name()?.to_str()? == "versions"
            && path.parent()?.parent()?.file_name()?.to_str()? == "claude"
        {
            return Some("claude");
        }
        match path.file_name()?.to_str()? {
            "claude" => Some("claude"),
            "codex" => Some("codex"),
            "opencode" => Some("opencode"),
            _ => None,
        }
    }
    pub fn ensure_current(&self) -> Result<()> {
        ensure!(
            Self::read(self.pid)? == *self,
            "Native process identity changed or PID was reused"
        );
        Ok(())
    }
    /// Verify a shell's actual foreground ownership before admitting one absolute command.
    pub fn ensure_foreground_owner(&self) -> Result<()> {
        let current = snapshot(self.pid)?;
        ensure!(
            current.identity == *self
                && self.pid == self.group
                && self.group != 0
                && self.terminal != 0
                && self.terminal != u32::MAX as u64
                && current.foreground_group == self.group,
            "Foreground shell identity changed"
        );
        Ok(())
    }
    pub fn ensure_foreground(&self, bridge_executable: &str) -> Result<()> {
        let current = snapshot(self.pid)?;
        ensure!(
            current.identity == *self,
            "Native process identity changed or PID was reused"
        );
        ensure!(
            self.terminal != 0
                && self.terminal != u32::MAX as u64
                && self.group != 0
                && current.foreground_group == self.group,
            "Native MCP parent is not the current foreground terminal process"
        );
        let pids = group_pids(self.group)?;
        let mut members = Vec::new();
        for pid in pids {
            // An unreadable or racing group member cannot prove uniqueness.
            let member = Self::read(pid)?;
            members.push(member);
        }
        validate_foreground_group(self, &current, &members, bridge_executable)?;
        Ok(())
    }

    /// Executable names of the processes that make [`Self::ensure_foreground`]
    /// refuse this still-current foreground CLI, to word why a control is off.
    /// Empty when there are none or that cannot be told; it admits nothing.
    pub fn foreground_extras(&self, bridge_executable: &str) -> Vec<String> {
        let leads_foreground = self.pid == self.group
            && snapshot(self.pid).is_ok_and(|current| {
                current.identity == *self && current.foreground_group == self.group
            });
        if !leads_foreground {
            return Vec::new();
        }
        let members = group_pids(self.group)
            .unwrap_or_default()
            .into_iter()
            // A member that exited since it was listed is not holding anything.
            .filter_map(|pid| Self::read(pid).ok());
        extra_names(self, members, bridge_executable)
    }

    /// Claude Code 2.x keeps a `caffeinate` child in its own process group for
    /// the whole of a turn and for minutes after. It never reads the terminal.
    fn admits(&self, member: &Self, bridge_executable: &str) -> bool {
        member == self
            || (member.parent == self.pid
                && member.uid == self.uid
                && (member.executable == bridge_executable
                    || (member.executable == CAFFEINATE && self.native_kind() == Some("claude"))))
    }
}

/// The system `caffeinate`, on the macOS volume that SIP protects.
const CAFFEINATE: &str = "/usr/bin/caffeinate";

fn extra_names(
    native: &ProcessIdentity,
    members: impl IntoIterator<Item = ProcessIdentity>,
    bridge_executable: &str,
) -> Vec<String> {
    let mut names: Vec<String> = members
        .into_iter()
        .filter(|member| !native.admits(member, bridge_executable))
        .filter_map(|member| {
            let name = Path::new(&member.executable).file_name()?.to_str()?;
            Some(name.to_owned())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Conservatively admit only the foreground CLI group leader and its direct
/// Drover bridge children. Extra workers/proxies/nested or replaced CLIs make
/// the current interactive process ambiguous; no inherited proof is used.
fn validate_foreground_group(
    expected: &ProcessIdentity,
    current: &Snapshot,
    members: &[ProcessIdentity],
    bridge_executable: &str,
) -> Result<()> {
    ensure!(
        current.identity == *expected,
        "Native process identity changed or PID was reused"
    );
    ensure!(
        expected.pid == expected.group
            && expected.group != 0
            && current.foreground_group == expected.group,
        "Native client is suspended, backgrounded or is not the foreground group leader"
    );
    ensure!(
        members.iter().filter(|p| *p == expected).count() == 1,
        "Current native process is missing or replaced"
    );
    for member in members {
        ensure!(
            expected.admits(member, bridge_executable),
            "Foreground terminal contains additional processes; current native CLI is unverifiable"
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn snapshot(pid: u32) -> Result<Snapshot> {
    ensure!(pid > 0 && pid <= i32::MAX as u32, "Invalid process ID");
    // libproc fills a fixed-size BSD process-info record. Read only after it
    // reports the entire record; zeroed storage is valid for this C struct.
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>();
    let read = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size as i32,
        )
    };
    ensure!(read == size as i32, "Native process metadata unavailable");
    let info = unsafe { info.assume_init() };
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let len =
        unsafe { libc::proc_pidpath(pid as i32, path.as_mut_ptr().cast(), path.len() as u32) };
    ensure!(
        len > 0 && (len as usize) < path.len(),
        "Native executable identity unavailable"
    );
    let executable = String::from_utf8(path[..len as usize].to_vec())?;
    Ok(Snapshot {
        identity: ProcessIdentity {
            pid: info.pbi_pid,
            parent: info.pbi_ppid,
            started: [info.pbi_start_tvsec, info.pbi_start_tvusec],
            group: info.pbi_pgid,
            terminal: info.e_tdev as u64,
            image: image_identity(pid, &executable)?,
            executable,
            uid: info.pbi_uid,
        },
        foreground_group: info.e_tpgid,
    })
}
// Fixed-layout public SDK records from sys/proc_info.h. libc provides the
// vnode record but not the surrounding VM region record.
#[cfg(target_os = "macos")]
#[repr(C)]
struct RegionInfo {
    protection: u32,
    max_protection: u32,
    inheritance: u32,
    flags: u32,
    offset: u64,
    behavior: u32,
    user_wired_count: u32,
    user_tag: u32,
    pages_resident: u32,
    pages_shared_now_private: u32,
    pages_swapped_out: u32,
    pages_dirtied: u32,
    ref_count: u32,
    shadow_depth: u32,
    share_mode: u32,
    private_pages_resident: u32,
    shared_pages_resident: u32,
    obj_id: u32,
    depth: u32,
    address: u64,
    size: u64,
}
#[cfg(target_os = "macos")]
#[repr(C)]
struct RegionWithPath {
    region: RegionInfo,
    vnode: libc::vnode_info_path,
}
#[cfg(target_os = "macos")]
fn image_identity(pid: u32, executable: &str) -> Result<ImageIdentity> {
    let mut address = 0;
    for _ in 0..128 {
        let mut record = std::mem::MaybeUninit::<RegionWithPath>::zeroed();
        let size = std::mem::size_of::<RegionWithPath>();
        let read = unsafe {
            libc::proc_pidinfo(
                pid as i32,
                8, /* PROC_PIDREGIONPATHINFO */
                address,
                record.as_mut_ptr().cast(),
                size as i32,
            )
        };
        ensure!(
            read == size as i32,
            "Mapped native executable identity unavailable"
        );
        let record = unsafe { record.assume_init() };
        let path: Vec<u8> = record
            .vnode
            .vip_path
            .iter()
            .flatten()
            .map(|v| *v as u8)
            .take_while(|v| *v != 0)
            .collect();
        if record.region.protection & 4 != 0 && path == executable.as_bytes() {
            let stat = record.vnode.vip_vi.vi_stat;
            ensure!(stat.vst_ino != 0, "Mapped executable inode unavailable");
            return Ok(ImageIdentity {
                device: stat.vst_dev as u64,
                inode: stat.vst_ino,
                address: record.region.address,
                modified: [stat.vst_mtime, stat.vst_mtimensec],
                changed: [stat.vst_ctime, stat.vst_ctimensec],
                size: u64::try_from(stat.vst_size)?,
            });
        }
        address = record
            .region
            .address
            .checked_add(record.region.size)
            .filter(|next| *next > address)
            .ok_or_else(|| anyhow::anyhow!("Invalid executable region metadata"))?;
    }
    anyhow::bail!("Mapped native executable identity not found")
}
#[cfg(target_os = "macos")]
fn group_pids(group: u32) -> Result<Vec<u32>> {
    let mut pids = vec![0i32; MAX_GROUP_PROCESSES];
    // Apple's libproc wrapper returns a PID count, not bytes:
    // https://github.com/apple-oss-distributions/xnu/blob/main/libsyscall/wrappers/libproc/libproc.c
    let count = unsafe {
        libc::proc_listpgrppids(
            group as i32,
            pids.as_mut_ptr().cast(),
            std::mem::size_of_val(pids.as_slice()) as i32,
        )
    };
    ensure!(
        count > 0 && (count as usize) < pids.len(),
        "Foreground process-group membership unavailable or truncated"
    );
    Ok(pids[..count as usize]
        .iter()
        .filter(|p| **p > 0)
        .map(|p| *p as u32)
        .collect())
}

/// Check only the private group whose exited leader the caller still owns
/// unreaped. This does not establish ownership of an arbitrary numeric PGID.
/// Darwin keeps that zombie leader in its bounded kernel membership result.
pub(crate) fn private_group_contains_only_leader(leader: u32) -> Result<bool> {
    ensure!(
        leader > 0 && leader <= i32::MAX as u32,
        "Invalid private group leader"
    );
    #[cfg(target_os = "macos")]
    {
        Ok(group_pids(leader)?.as_slice() == [leader])
    }
    #[cfg(not(target_os = "macos"))]
    {
        anyhow::bail!("Exited private-group membership proof is unavailable on this platform")
    }
}

#[cfg(target_os = "linux")]
fn snapshot(pid: u32) -> Result<Snapshot> {
    use std::os::unix::fs::MetadataExt;
    ensure!(pid > 0, "Invalid process ID");
    let directory = format!("/proc/{pid}");
    let text = std::fs::read_to_string(format!("{directory}/stat"))?;
    // comm may contain spaces/parentheses; fields after its final ')' begin at 3.
    let tail = text
        .rsplit_once(')')
        .context("Unparseable process metadata")?
        .1;
    let fields: Vec<_> = tail.split_whitespace().collect();
    let field = |number: usize| -> Result<i64> {
        Ok(fields
            .get(number - 3)
            .context("Incomplete process metadata")?
            .parse()?)
    };
    let parent = u32::try_from(field(4)?)?;
    let group = u32::try_from(field(5)?)?;
    let terminal = field(7)? as u32 as u64;
    let foreground_group = u32::try_from(field(8)?).unwrap_or(0);
    let started = u64::try_from(field(22)?)?;
    let executable = std::fs::read_link(format!("{directory}/exe"))?
        .into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("Unparseable native executable path"))?;
    let uid = std::fs::metadata(directory)?.uid();
    // /proc/PID/exe dereferences the actual running image, even after its old
    // pathname is replaced. Never stat the independently resolved PATH binary.
    let image = std::fs::metadata(format!("/proc/{pid}/exe"))?;
    let image = ImageIdentity {
        device: image.dev(),
        inode: image.ino(),
        address: u64::try_from(field(26)?)?,
        modified: [image.mtime(), image.mtime_nsec()],
        changed: [image.ctime(), image.ctime_nsec()],
        size: image.size(),
    };
    Ok(Snapshot {
        identity: ProcessIdentity {
            pid,
            parent,
            started: [0, started],
            group,
            terminal,
            executable,
            uid,
            image,
        },
        foreground_group,
    })
}
#[cfg(target_os = "linux")]
fn group_pids(group: u32) -> Result<Vec<u32>> {
    let mut pids = Vec::new();
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|v| v.parse::<u32>().ok())
        else {
            continue;
        };
        // Unrelated processes can legitimately be inaccessible. Inspect only
        // their stat group field before requiring access to member identities.
        let Ok(text) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((_, tail)) = text.rsplit_once(')') else {
            continue;
        };
        if tail
            .split_whitespace()
            .nth(2)
            .and_then(|v| v.parse::<u32>().ok())
            == Some(group)
        {
            pids.push(pid);
            ensure!(
                pids.len() < MAX_GROUP_PROCESSES,
                "Foreground process-group membership truncated"
            );
        }
    }
    ensure!(
        !pids.is_empty(),
        "Foreground process-group membership unavailable"
    );
    Ok(pids)
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn snapshot(_: u32) -> Result<Snapshot> {
    anyhow::bail!("Native process attestation is unavailable on this platform")
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn group_pids(_: u32) -> Result<Vec<u32>> {
    anyhow::bail!("Native process attestation is unavailable on this platform")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn native() -> ProcessIdentity {
        ProcessIdentity {
            pid: 42,
            parent: 10,
            started: [7, 123],
            group: 42,
            terminal: 99,
            executable: "/test/claude".into(),
            uid: 501,
            image: ImageIdentity {
                device: 1,
                inode: 2,
                address: 3,
                modified: [4, 5],
                changed: [6, 7],
                size: 8,
            },
        }
    }
    fn bridge() -> ProcessIdentity {
        ProcessIdentity {
            pid: 43,
            parent: 42,
            started: [8, 124],
            group: 42,
            terminal: 99,
            executable: "/test/drover".into(),
            uid: 501,
            image: ImageIdentity {
                device: 1,
                inode: 2,
                address: 3,
                modified: [4, 5],
                changed: [6, 7],
                size: 8,
            },
        }
    }
    #[test]
    fn only_claude_s_own_caffeinate_child_shares_its_terminal() {
        let caffeinate = ProcessIdentity {
            pid: 44,
            executable: CAFFEINATE.into(),
            ..bridge()
        };
        let admits =
            |cli: &ProcessIdentity, member: &ProcessIdentity| cli.admits(member, "/test/drover");
        assert!(admits(&native(), &caffeinate));
        for refused in [
            ProcessIdentity {
                parent: 7,
                ..caffeinate.clone()
            },
            ProcessIdentity {
                executable: "/tmp/caffeinate".into(),
                ..caffeinate.clone()
            },
        ] {
            assert!(!admits(&native(), &refused), "{refused:?}");
        }
        let codex = ProcessIdentity {
            executable: "/test/codex".into(),
            ..native()
        };
        assert!(!admits(&codex, &caffeinate));
    }
    #[test]
    fn foreground_proof_rejects_pid_reuse_background_and_nested_replacement() {
        let parent = native();
        let mut current = Snapshot {
            identity: parent.clone(),
            foreground_group: 42,
        };
        let mut members = vec![parent.clone(), bridge()];
        assert!(validate_foreground_group(&parent, &current, &members, "/test/drover").is_ok());
        current.foreground_group = 91;
        assert!(
            validate_foreground_group(&parent, &current, &members, "/test/drover").is_err(),
            "A still-living old/background CLI is not current"
        );
        current.foreground_group = 42;
        current.identity.started[1] += 1;
        assert!(
            validate_foreground_group(&parent, &current, &members, "/test/drover").is_err(),
            "PID reuse cannot borrow an earlier version"
        );
        current.identity = parent.clone();
        current.identity.image.inode += 1;
        assert!(
            validate_foreground_group(&parent, &current, &members, "/test/drover").is_err(),
            "Same PID/start/path after executable-image replacement cannot reuse proof"
        );
        current.identity = parent.clone();
        let mut replacement = parent.clone();
        replacement.pid = 44;
        replacement.parent = 42;
        replacement.started = [9, 125];
        replacement.executable = "/test/another-native-binary".into();
        members.push(replacement);
        assert_eq!(
            extra_names(&parent, members.clone(), "/test/drover"),
            ["another-native-binary"]
        );
        assert!(
            validate_foreground_group(&parent, &current, &members, "/test/drover").is_err(),
            "Even same-group replacements/proxies make the active process unverifiable"
        );
    }
    #[test]
    fn os_process_identity_is_stable_but_modified_start_evidence_is_rejected() {
        let observed = ProcessIdentity::current().unwrap();
        observed.ensure_current().unwrap();
        let mut reused = observed;
        reused.started[1] = reused.started[1].wrapping_add(1);
        assert!(reused.ensure_current().is_err());
    }
}
