use anyhow::{Context, Result};
use lumaclip_core::names_program;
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

/// Calls `each` with the ID, the parent's ID and the file name of every running process.
fn for_each_process(mut each: impl FnMut(u32, u32, &str)) -> Result<()> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
            .context("CreateToolhelp32Snapshot failed")?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // One string for all the names: there are hundreds of processes.
        let mut exe_name = String::with_capacity(64);
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            let units = entry.szExeFile.iter().copied().take_while(|&c| c != 0);
            exe_name.clear();
            exe_name.extend(
                char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)),
            );
            each(entry.th32ProcessID, entry.th32ParentProcessID, &exe_name);
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    Ok(())
}

/// Takes a fast snapshot of running Windows processes `(pid -> ProcessInfo)`.
pub fn snapshot_processes() -> Result<HashMap<u32, ProcessInfo>> {
    let mut map = HashMap::with_capacity(256);
    for_each_process(|pid, parent_pid, exe_name| {
        map.insert(
            pid,
            ProcessInfo {
                pid,
                parent_pid,
                exe_name: exe_name.to_string(),
            },
        );
    })?;
    Ok(map)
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

/// The programs of `listed` that are in `map`: the root process and the file name of each, in
/// the order of the list. A program that was started twice is there twice.
pub fn running_programs_in_map(
    map: &HashMap<u32, ProcessInfo>,
    listed: &[String],
) -> Vec<(u32, String)> {
    let mut programs: Vec<(u32, String)> = Vec::new();
    for entry in listed {
        let mut roots: Vec<(u32, &str)> = map
            .values()
            .filter(|p| names_program(entry, &p.exe_name))
            .map(|p| (resolve_root_pid_in_map(map, p.pid), p.exe_name.as_str()))
            .collect();
        roots.sort_unstable();
        for (root, exe_name) in roots {
            if !programs.iter().any(|(pid, _)| *pid == root) {
                programs.push((root, exe_name.to_string()));
            }
        }
    }
    programs
}

/// The programs of `listed` that are running now, as in [`running_programs_in_map`]. Goes
/// through all processes, which takes a few milliseconds: ask every few seconds, not more.
pub fn running_programs(listed: &[String]) -> Result<Vec<(u32, String)>> {
    let mut found = HashMap::new();
    for_each_process(|pid, parent_pid, exe_name| {
        if listed.iter().any(|entry| names_program(entry, exe_name)) {
            found.insert(
                pid,
                ProcessInfo {
                    pid,
                    parent_pid,
                    exe_name: exe_name.to_string(),
                },
            );
        }
    })?;
    Ok(running_programs_in_map(&found, listed))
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
        // Always lists the roots in the same order, lowest first.
        for _ in 0..20 {
            let found = running_programs_in_map(&map, &exes);
            assert_eq!(found.iter().map(|(pid, _)| *pid).collect::<Vec<_>>(), [200, 500]);
        }

        // Introduce a parent cycle 200 -> 202 -> 201 -> 200
        map.get_mut(&200).unwrap().parent_pid = 202;
        let root = resolve_root_pid_in_map(&map, 201);
        assert!(root == 200 || root == 201 || root == 202);
        // Must be deterministic for the same starting PID
        assert_eq!(resolve_root_pid_in_map(&map, 201), root);
    }

    #[test]
    fn every_listed_program_that_runs_is_found_however_it_is_written() {
        let map = HashMap::from([
            proc_info(100, 4, "explorer.exe"),
            proc_info(200, 100, "Discord.exe"),
            proc_info(201, 200, "Discord.exe"),
            proc_info(300, 100, "ts3client_win64.exe"),
            proc_info(400, 100, "Spotify.exe"),
            // Its helper has another name and belongs to it, not to the list.
            proc_info(301, 300, "package_inst.exe"),
        ]);
        let found = |listed: &[&str]| -> Vec<(u32, String)> {
            let listed: Vec<String> = listed.iter().map(|s| s.to_string()).collect();
            running_programs_in_map(&map, &listed)
        };
        let discord = (200, "Discord.exe".to_string());
        let teamspeak = (300, "ts3client_win64.exe".to_string());

        // Discord sits in the tray, the talk is on TeamSpeak: both are found.
        assert_eq!(
            found(&["Discord.exe", "DiscordPTB.exe", "ts3client_win64.exe"]),
            [discord.clone(), teamspeak.clone()]
        );
        // The list decides the order, not when a program was started.
        assert_eq!(found(&["TS3Client_win64", "discord"]), [teamspeak.clone(), discord.clone()]);
        // Without .exe, as a whole path, in quotes, and written twice.
        assert_eq!(
            found(&[r#""C:\Users\A\AppData\Local\Discord\Discord.exe""#, "Discord"]),
            [discord]
        );
        assert!(found(&["Mumble.exe", ""]).is_empty());
        assert!(found(&[]).is_empty());
    }

    #[test]
    fn a_running_program_is_found_by_its_file_name() {
        let own = std::env::current_exe().unwrap();
        let own_name = own.file_name().unwrap().to_string_lossy().into_owned();
        let listed = vec!["No such program.exe".to_string(), own_name.clone()];
        let found = running_programs(&listed).unwrap();
        // Another copy of these tests may run at the same time.
        assert!(found.iter().any(|(_, name)| *name == own_name), "{found:?}");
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
