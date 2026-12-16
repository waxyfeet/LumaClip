use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet, VecDeque};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};

#[derive(Debug, Clone)]
pub struct ProcessInfo {
    pub pid: u32,
    pub parent_pid: u32,
    pub exe_name: String,
}

/// Takes a fast snapshot of running Windows processes `(pid -> ProcessInfo)`.
pub fn snapshot_processes() -> Result<HashMap<u32, ProcessInfo>> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
            .context("CreateToolhelp32Snapshot failed")?;
        let mut map = HashMap::with_capacity(256);
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe_name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                map.insert(
                    entry.th32ProcessID,
                    ProcessInfo {
                        pid: entry.th32ProcessID,
                        parent_pid: entry.th32ParentProcessID,
                        exe_name,
                    },
                );
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        Ok(map)
    }
}

/// Walks upward from `pid` in `map` while the parent shares the exact same executable name,
/// guarded against parent-PID cycles.
pub fn resolve_root_pid_in_map(map: &HashMap<u32, ProcessInfo>, pid: u32) -> u32 {
    let Some(start) = map.get(&pid) else {
        return pid;
    };
    let target_exe = &start.exe_name;
    let mut current = pid;
    let mut visited = HashSet::with_capacity(16);
    visited.insert(current);

    for _ in 0..64 {
        let Some(info) = map.get(&current) else {
            break;
        };
        if info.parent_pid == 0 || visited.contains(&info.parent_pid) {
            break;
        }
        match map.get(&info.parent_pid) {
            Some(parent) if parent.exe_name.eq_ignore_ascii_case(target_exe) => {
                visited.insert(parent.pid);
                current = parent.pid;
            }
            _ => break,
        }
    }
    current
}

/// Walks upward from `pid` while the parent shares the exact same executable name.
/// Essential for Electron apps (`Discord.exe`, `Spotify.exe`) where audio renders in a
/// sibling utility subprocess — attaching `INCLUDE_TARGET_PROCESS_TREE` to the root PID
/// guarantees every audio subprocess is captured!
pub fn resolve_root_pid(pid: u32) -> u32 {
    let Ok(map) = snapshot_processes() else {
        return pid;
    };
    resolve_root_pid_in_map(&map, pid)
}

/// Deterministically finds the root PID for any of the given executable names
/// (e.g., `["Discord.exe", "DiscordPTB.exe"]`) inside `map`.
/// When multiple instances match the same executable name, selects the lowest root PID.
pub fn find_root_pid_for_executable_in_map(
    map: &HashMap<u32, ProcessInfo>,
    exe_names: &[String],
) -> Option<(u32, String)> {
    for exe in exe_names {
        let best = map
            .values()
            .filter(|p| p.exe_name.eq_ignore_ascii_case(exe))
            .map(|p| (resolve_root_pid_in_map(map, p.pid), p.exe_name.clone()))
            .min_by_key(|(root_pid, _)| *root_pid);
        if best.is_some() {
            return best;
        }
    }
    None
}

/// Finds the root PID for any of the given executable names (e.g., `["Discord.exe", "DiscordPTB.exe"]`).
pub fn find_root_pid_for_executable(exe_names: &[String]) -> Option<(u32, String)> {
    let map = snapshot_processes().ok()?;
    find_root_pid_for_executable_in_map(&map, exe_names)
}

/// Collects `root_pid` and all descendant PIDs in `map` deterministically (sorted ascending),
/// using a visited set so cyclic `parent_pid` chains cannot cause infinite loops.
pub fn collect_descendant_pids(map: &HashMap<u32, ProcessInfo>, root_pid: u32) -> Vec<u32> {
    if !map.contains_key(&root_pid) {
        return Vec::new();
    }

    let mut children_by_parent: HashMap<u32, Vec<u32>> = HashMap::new();
    for info in map.values() {
        if info.parent_pid != 0 && info.parent_pid != info.pid {
            children_by_parent
                .entry(info.parent_pid)
                .or_default()
                .push(info.pid);
        }
    }
    for kids in children_by_parent.values_mut() {
        kids.sort_unstable();
    }

    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    let mut result = Vec::new();

    visited.insert(root_pid);
    queue.push_back(root_pid);

    while let Some(pid) = queue.pop_front() {
        result.push(pid);
        if let Some(kids) = children_by_parent.get(&pid) {
            for &child_pid in kids {
                if visited.insert(child_pid) {
                    queue.push_back(child_pid);
                }
            }
        }
    }

    result.sort_unstable();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_info(pid: u32, parent_pid: u32, exe_name: &str) -> (u32, ProcessInfo) {
        (
            pid,
            ProcessInfo {
                pid,
                parent_pid,
                exe_name: exe_name.to_string(),
            },
        )
    }

    #[test]
    fn resolve_root_pid_is_deterministic_and_handles_cycles() {
        let mut map = HashMap::from([
            proc_info(100, 4, "explorer.exe"),
            proc_info(200, 100, "Discord.exe"),
            proc_info(201, 200, "Discord.exe"),
            proc_info(202, 201, "Discord.exe"),
            // Separate instance with higher PID
            proc_info(500, 100, "Discord.exe"),
            proc_info(501, 500, "Discord.exe"),
        ]);

        assert_eq!(resolve_root_pid_in_map(&map, 202), 200);
        assert_eq!(resolve_root_pid_in_map(&map, 501), 500);
        let exes = vec!["Discord.exe".to_string()];
        // Always picks the lowest root PID deterministically
        for _ in 0..20 {
            let found = find_root_pid_for_executable_in_map(&map, &exes).unwrap();
            assert_eq!(found.0, 200);
        }

        // Introduce a parent cycle 200 -> 202 -> 201 -> 200
        map.get_mut(&200).unwrap().parent_pid = 202;
        let root = resolve_root_pid_in_map(&map, 201);
        assert!(root == 200 || root == 201 || root == 202);
        // Must be deterministic for the same starting PID
        assert_eq!(resolve_root_pid_in_map(&map, 201), root);
    }

    #[test]
    fn collect_descendant_pids_guards_cycles_and_self_loops() {
        let map = HashMap::from([
            // Cycle 10 -> 20 -> 30 -> 10
            proc_info(10, 30, "Discord.exe"),
            proc_info(20, 10, "Discord.exe"),
            proc_info(30, 20, "Discord.exe"),
            // Self-looping process
            proc_info(40, 40, "Discord.exe"),
            // Separate tree
            proc_info(1, 0, "explorer.exe"),
            proc_info(99, 1, "notepad.exe"),
        ]);

        let descendants = collect_descendant_pids(&map, 10);
        assert_eq!(descendants, vec![10, 20, 30]);

        let self_loop = collect_descendant_pids(&map, 40);
        assert_eq!(self_loop, vec![40]);

        let separate = collect_descendant_pids(&map, 1);
        assert_eq!(separate, vec![1, 99]);

        // Non-existent root
        assert!(collect_descendant_pids(&map, 777).is_empty());
    }
}
