use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::process::Command;

#[derive(Clone, Debug, Default, Serialize)]
pub struct PerformanceCounts {
    pub process_count: u32,
    pub thread_count: u32,
    pub handle_count: u32,
    pub commit_total_bytes: u64,
    pub commit_limit_bytes: u64,
    pub system_cache_bytes: u64,
    pub kernel_paged_bytes: u64,
    pub kernel_nonpaged_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessPriority {
    Realtime,
    High,
    AboveNormal,
    Normal,
    BelowNormal,
    Idle,
}

impl ProcessPriority {
    pub fn label(self) -> &'static str {
        match self {
            Self::Realtime => "Tempo real",
            Self::High => "Alta",
            Self::AboveNormal => "Acima do normal",
            Self::Normal => "Normal",
            Self::BelowNormal => "Abaixo do normal",
            Self::Idle => "Baixa",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
}

#[derive(Clone, Debug, Serialize)]
pub struct ServiceEntry {
    pub name: String,
    pub display_name: String,
    pub pid: Option<u32>,
    pub status: ServiceState,
    pub group: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ServiceState {
    Running,
    Stopped,
    Paused,
    Pending,
}

#[derive(Clone, Debug, Serialize)]
pub struct StartupEntry {
    pub name: String,
    pub command: String,
    pub scope: &'static str,
    pub is_system: bool,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct GpuInfo {
    pub name: String,
    pub dedicated_vram_bytes: u64,
    pub shared_mem_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct RawProcessSample {
    pub pid: u32,
    pub parent_pid: Option<u32>,
    pub name: String,
    pub cpu_time_100ns: u64,
    pub memory_bytes: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::core::{BOOL, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, FILETIME, HWND, LPARAM};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    };
    use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        KEY_READ, REG_SZ, REG_VALUE_TYPE,
    };
    use windows::Win32::System::Services::{
        CloseServiceHandle, EnumServicesStatusExW, OpenSCManagerW, ENUM_SERVICE_STATUS_PROCESSW,
        SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_PAUSED,
        SERVICE_RUNNING, SERVICE_STATE_ALL, SERVICE_STOPPED, SERVICE_WIN32,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowLongW, GetWindowTextLengthW, GetWindowThreadProcessId,
        IsWindowVisible, GWL_EXSTYLE, GW_OWNER, WS_EX_TOOLWINDOW,
    };

    struct ScHandleGuard(SC_HANDLE);
    impl Drop for ScHandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: Handle was returned by OpenSCManagerW and is owned exclusively by this guard.
                let _ = unsafe { CloseServiceHandle(self.0) };
            }
        }
    }

    struct HkeyGuard(HKEY);
    impl Drop for HkeyGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: HKEY was opened by RegOpenKeyExW and is owned exclusively by this guard.
                let _ = unsafe { RegCloseKey(self.0) };
            }
        }
    }

    struct VisibleWindowsCtx {
        pids: HashSet<u32>,
    }

    unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to a valid `VisibleWindowsCtx` on the stack of `visible_window_pids`.
        let ctx = unsafe { &mut *(lparam.0 as *mut VisibleWindowsCtx) };

        // SAFETY: Querying window visibility and styles for an enumerated HWND is safe.
        let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        if !visible {
            return BOOL(1);
        }

        // Skip owned windows and tool windows (same heuristic as Task Manager "Apps" group).
        // SAFETY: Standard Win32 window queries on an enumerated HWND.
        let owner = unsafe { GetWindow(hwnd, GW_OWNER) };
        if owner.is_ok_and(|h| !h.is_invalid()) {
            return BOOL(1);
        }
        // SAFETY: Reading extended window style.
        let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return BOOL(1);
        }
        // SAFETY: Checking title length.
        let title_len = unsafe { GetWindowTextLengthW(hwnd) };
        if title_len <= 0 {
            return BOOL(1);
        }

        let mut pid: u32 = 0;
        // SAFETY: `pid` is a valid mutable u32 pointer.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid != 0 {
            ctx.pids.insert(pid);
        }
        BOOL(1)
    }

    pub fn visible_window_pids() -> HashSet<u32> {
        let mut ctx = VisibleWindowsCtx {
            pids: HashSet::new(),
        };
        let ptr = &mut ctx as *mut VisibleWindowsCtx as isize;
        // SAFETY: `enum_windows_cb` only accesses `ctx` synchronously during `EnumWindows`.
        let _ = unsafe { EnumWindows(Some(enum_windows_cb), LPARAM(ptr)) };
        ctx.pids
    }

    pub fn system_performance_counts() -> PerformanceCounts {
        let mut info = PERFORMANCE_INFORMATION {
            cb: std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is properly sized with `cb = size_of::<PERFORMANCE_INFORMATION>()`.
        let ok = unsafe {
            GetPerformanceInfo(
                &mut info,
                std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32,
            )
        };
        if ok.is_ok() {
            let page = info.PageSize as u64;
            PerformanceCounts {
                process_count: info.ProcessCount,
                thread_count: info.ThreadCount,
                handle_count: info.HandleCount,
                commit_total_bytes: (info.CommitTotal as u64).saturating_mul(page),
                commit_limit_bytes: (info.CommitLimit as u64).saturating_mul(page),
                system_cache_bytes: (info.SystemCache as u64).saturating_mul(page),
                kernel_paged_bytes: (info.KernelPaged as u64).saturating_mul(page),
                kernel_nonpaged_bytes: (info.KernelNonpaged as u64).saturating_mul(page),
            }
        } else {
            PerformanceCounts::default()
        }
    }

    fn pwstr_to_string(ptr: PWSTR) -> String {
        if ptr.is_null() {
            return String::new();
        }
        // SAFETY: Win32 guarantees null-terminated UTF-16 strings in `ENUM_SERVICE_STATUS_PROCESSW`.
        unsafe { ptr.to_string().unwrap_or_default() }
    }

    pub fn enumerate_services() -> Vec<ServiceEntry> {
        // SAFETY: Opening local Service Control Manager with read-only enumerate access.
        let scm = match unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE) } {
            Ok(h) => ScHandleGuard(h),
            Err(_) => return Vec::new(),
        };

        let mut bytes_needed: u32 = 0;
        let mut services_returned: u32 = 0;
        let mut resume_handle: u32 = 0;

        // First call to determine buffer size.
        // SAFETY: Passing None buffer with 0 size queries the required byte length.
        let first = unsafe {
            EnumServicesStatusExW(
                scm.0,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                None,
                &mut bytes_needed,
                &mut services_returned,
                Some(&mut resume_handle),
                PCWSTR::null(),
            )
        };

        if let Err(err) = first {
            if err.code() != ERROR_MORE_DATA.to_hresult() || bytes_needed == 0 {
                return Vec::new();
            }
        }

        let mut buffer = vec![0u8; bytes_needed as usize];
        // SAFETY: `buffer` has at least `bytes_needed` writable bytes.
        let res = unsafe {
            EnumServicesStatusExW(
                scm.0,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                Some(&mut buffer),
                &mut bytes_needed,
                &mut services_returned,
                Some(&mut resume_handle),
                PCWSTR::null(),
            )
        };
        if res.is_err() {
            return Vec::new();
        }

        let count = services_returned as usize;
        let struct_size = std::mem::size_of::<ENUM_SERVICE_STATUS_PROCESSW>();
        if count * struct_size > buffer.len() {
            return Vec::new();
        }

        // SAFETY: `EnumServicesStatusExW` wrote `count` valid `ENUM_SERVICE_STATUS_PROCESSW` entries at the start of `buffer`.
        let entries = unsafe {
            std::slice::from_raw_parts(
                buffer.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW,
                count,
            )
        };

        let mut list: Vec<ServiceEntry> = entries
            .iter()
            .map(|item| {
                let name = pwstr_to_string(item.lpServiceName);
                let display_name = pwstr_to_string(item.lpDisplayName);
                let pid = if item.ServiceStatusProcess.dwProcessId != 0 {
                    Some(item.ServiceStatusProcess.dwProcessId)
                } else {
                    None
                };
                let status = match item.ServiceStatusProcess.dwCurrentState {
                    SERVICE_RUNNING => ServiceState::Running,
                    SERVICE_STOPPED => ServiceState::Stopped,
                    SERVICE_PAUSED => ServiceState::Paused,
                    _ => ServiceState::Pending,
                };
                ServiceEntry {
                    name,
                    display_name,
                    pid,
                    status,
                    group: String::new(),
                }
            })
            .collect();

        list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        list
    }

    fn read_approved_map(root: HKEY, subkey: &str) -> HashMap<String, bool> {
        let mut map = HashMap::new();
        let wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey = HKEY::default();
        // SAFETY: `wide` is null-terminated UTF-16 and `hkey` receives the opened handle.
        if unsafe { RegOpenKeyExW(root, PCWSTR(wide.as_ptr()), Some(0), KEY_READ, &mut hkey) }.is_err() {
            return map;
        }
        let _guard = HkeyGuard(hkey);

        let mut index = 0u32;
        let mut name_buf = vec![0u16; 512];
        let mut data_buf = vec![0u8; 64];
        loop {
            let mut name_len = name_buf.len() as u32;
            let mut data_len = data_buf.len() as u32;
            let mut val_type = REG_VALUE_TYPE::default();
            // SAFETY: Buffers and lengths are valid for `RegEnumValueW`.
            let status = unsafe {
                RegEnumValueW(
                    hkey,
                    index,
                    Some(PWSTR(name_buf.as_mut_ptr())),
                    &mut name_len,
                    None,
                    Some(&mut val_type.0),
                    Some(data_buf.as_mut_ptr()),
                    Some(&mut data_len),
                )
            };
            if status.is_err() {
                break;
            }
            let name = OsString::from_wide(&name_buf[..name_len as usize])
                .to_string_lossy()
                .to_string();
            // Windows StartupApproved binary blob: first byte 0x02 (or even) = enabled, 0x03 (or odd) = disabled.
            let enabled = data_len == 0 || (data_buf[0] % 2 == 0);
            map.insert(name.to_lowercase(), enabled);
            index += 1;
        }
        map
    }

    fn read_run_key(
        root: HKEY,
        subkey: &str,
        approved_subkey: &str,
        scope: &'static str,
        is_system: bool,
        out: &mut Vec<StartupEntry>,
    ) {
        let approved = read_approved_map(root, approved_subkey);
        let wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey = HKEY::default();
        // SAFETY: `wide` is null-terminated UTF-16 and `hkey` receives the opened handle.
        if unsafe { RegOpenKeyExW(root, PCWSTR(wide.as_ptr()), Some(0), KEY_READ, &mut hkey) }.is_err() {
            return;
        }
        let _guard = HkeyGuard(hkey);

        let mut index = 0u32;
        let mut name_buf = vec![0u16; 512];
        let mut data_buf = vec![0u8; 4096];
        loop {
            let mut name_len = name_buf.len() as u32;
            let mut data_len = data_buf.len() as u32;
            let mut val_type = REG_VALUE_TYPE::default();
            // SAFETY: Buffers and lengths are valid for `RegEnumValueW`.
            let status = unsafe {
                RegEnumValueW(
                    hkey,
                    index,
                    Some(PWSTR(name_buf.as_mut_ptr())),
                    &mut name_len,
                    None,
                    Some(&mut val_type.0),
                    Some(data_buf.as_mut_ptr()),
                    Some(&mut data_len),
                )
            };
            if status.is_err() {
                break;
            }
            let name = OsString::from_wide(&name_buf[..name_len as usize])
                .to_string_lossy()
                .to_string();
            let command = if val_type == REG_SZ && data_len >= 2 {
                let u16_len = (data_len as usize) / 2;
                let mut u16s = Vec::with_capacity(u16_len);
                for chunk in data_buf[..u16_len * 2].chunks_exact(2) {
                    let val = u16::from_le_bytes([chunk[0], chunk[1]]);
                    if val == 0 {
                        break;
                    }
                    u16s.push(val);
                }
                OsString::from_wide(&u16s).to_string_lossy().to_string()
            } else {
                String::new()
            };
            let enabled = approved.get(&name.to_lowercase()).copied().unwrap_or(true);
            out.push(StartupEntry {
                name,
                command,
                scope,
                is_system,
                enabled,
            });
            index += 1;
        }
    }

    pub fn enumerate_startup_items() -> Vec<StartupEntry> {
        let mut out = Vec::new();
        read_run_key(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run",
            "Usuário",
            false,
            &mut out,
        );
        read_run_key(
            HKEY_LOCAL_MACHINE,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run",
            "Sistema",
            true,
            &mut out,
        );
        if let Ok(appdata) = std::env::var("APPDATA") {
            let startup_dir = std::path::PathBuf::from(appdata)
                .join(r"Microsoft\Windows\Start Menu\Programs\Startup");
            if let Ok(entries) = std::fs::read_dir(startup_dir) {
                let approved = read_approved_map(
                    HKEY_CURRENT_USER,
                    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder",
                );
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                        continue;
                    };
                    if !ext.eq_ignore_ascii_case("lnk") && !ext.eq_ignore_ascii_case("exe") {
                        continue;
                    }
                    let name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default()
                        .to_string();
                    if name.is_empty() {
                        continue;
                    }
                    let file_key = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&name)
                        .to_lowercase();
                    let enabled = approved.get(&file_key).copied().unwrap_or(true);
                    out.push(StartupEntry {
                        name,
                        command: path.to_string_lossy().to_string(),
                        scope: "Pasta Inicializar",
                        is_system: false,
                        enabled,
                    });
                }
            }
        }
        out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        out
    }

    pub fn set_startup_enabled(name: &str, is_system: bool, enabled: bool) -> Result<(), String> {
        use windows::Win32::System::Registry::{
            RegCreateKeyExW, RegSetValueExW, KEY_SET_VALUE, REG_BINARY, REG_OPTION_NON_VOLATILE,
        };
        let root = if is_system {
            HKEY_LOCAL_MACHINE
        } else {
            HKEY_CURRENT_USER
        };
        let subkey = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
        let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey = HKEY::default();
        // SAFETY: `subkey_w` is null-terminated UTF-16 and `hkey` receives the opened/created key.
        let res = unsafe {
            RegCreateKeyExW(
                root,
                PCWSTR(subkey_w.as_ptr()),
                Some(0),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
        };
        if res.is_err() {
            return Err("Acesso negado ao Registro (tente como Administrador)".to_string());
        }
        let _guard = HkeyGuard(hkey);
        let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut blob = [0u8; 12];
        blob[0] = if enabled { 0x02 } else { 0x03 };
        // SAFETY: `name_w` is null-terminated UTF-16 and `blob` has 12 valid bytes.
        let set_res = unsafe { RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), Some(0), REG_BINARY, Some(&blob)) };
        if set_res.is_err() {
            return Err("Não foi possível gravar alteração no Registro".to_string());
        }
        Ok(())
    }

    pub fn set_process_priority(pid: u32, priority: ProcessPriority) -> bool {
        use windows::Win32::System::Threading::{
            OpenProcess, SetPriorityClass, ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS,
            HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
            PROCESS_SET_INFORMATION, REALTIME_PRIORITY_CLASS,
        };
        let class = match priority {
            ProcessPriority::Realtime => REALTIME_PRIORITY_CLASS,
            ProcessPriority::High => HIGH_PRIORITY_CLASS,
            ProcessPriority::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
            ProcessPriority::Normal => NORMAL_PRIORITY_CLASS,
            ProcessPriority::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
            ProcessPriority::Idle => IDLE_PRIORITY_CLASS,
        };
        // SAFETY: Requesting PROCESS_SET_INFORMATION for target PID.
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_SET_INFORMATION, false, pid) }) else {
            return false;
        };
        // SAFETY: `handle` is valid and owned by this function.
        let ok = unsafe { SetPriorityClass(handle, class) }.is_ok();
        // SAFETY: Closing owned handle.
        let _ = unsafe { CloseHandle(handle) };
        ok
    }

    pub fn get_process_affinity(pid: u32) -> Option<(usize, usize)> {
        use windows::Win32::System::Threading::{
            GetProcessAffinityMask, OpenProcess, PROCESS_QUERY_INFORMATION,
        };
        // SAFETY: Requesting PROCESS_QUERY_INFORMATION for target PID.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, false, pid) }.ok()?;
        let mut proc_mask = 0usize;
        let mut sys_mask = 0usize;
        // SAFETY: `proc_mask` and `sys_mask` are valid stack variables.
        let ok = unsafe { GetProcessAffinityMask(handle, &mut proc_mask, &mut sys_mask) }.is_ok();
        // SAFETY: Closing owned handle.
        let _ = unsafe { CloseHandle(handle) };
        if ok {
            Some((proc_mask, sys_mask))
        } else {
            None
        }
    }

    pub fn set_process_affinity(pid: u32, mask: usize) -> bool {
        use windows::Win32::System::Threading::{
            OpenProcess, SetProcessAffinityMask, PROCESS_SET_INFORMATION,
        };
        if mask == 0 {
            return false;
        }
        // SAFETY: Requesting PROCESS_SET_INFORMATION for target PID.
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_SET_INFORMATION, false, pid) }) else {
            return false;
        };
        // SAFETY: `handle` is valid and `mask` is non-zero.
        let ok = unsafe { SetProcessAffinityMask(handle, mask) }.is_ok();
        // SAFETY: Closing owned handle.
        let _ = unsafe { CloseHandle(handle) };
        ok
    }

    pub fn control_service(name: &str, action: ServiceAction) -> Result<(), String> {
        use windows::Win32::System::Services::{
            ControlService, OpenServiceW, StartServiceW, SC_MANAGER_CONNECT,
            SERVICE_CONTROL_STOP, SERVICE_START, SERVICE_STATUS, SERVICE_STOP,
        };
        // SAFETY: Connecting to local SCM.
        let scm = ScHandleGuard(
            unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
                .map_err(|_| "Falha ao conectar ao gerenciador de serviços".to_string())?,
        );
        let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let access = match action {
            ServiceAction::Start => SERVICE_START,
            ServiceAction::Stop => SERVICE_STOP,
            ServiceAction::Restart => SERVICE_START | SERVICE_STOP,
        };
        // SAFETY: `scm.0` is valid and `name_w` is null-terminated UTF-16.
        let svc = ScHandleGuard(
            unsafe { OpenServiceW(scm.0, PCWSTR(name_w.as_ptr()), access) }
                .map_err(|_| "Acesso negado (execute como Administrador)".to_string())?,
        );
        if matches!(action, ServiceAction::Stop | ServiceAction::Restart) {
            let mut status = SERVICE_STATUS::default();
            // SAFETY: `svc.0` is valid and `status` is stack-allocated.
            if unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) }.is_err()
                && action == ServiceAction::Stop
            {
                return Err("Não foi possível parar o serviço (Acesso negado ou dependentes)".to_string());
            }
            if action == ServiceAction::Restart {
                std::thread::sleep(std::time::Duration::from_millis(600));
            }
        }
        if matches!(action, ServiceAction::Start | ServiceAction::Restart) {
            // SAFETY: `svc.0` is valid and no arguments are passed.
            unsafe { StartServiceW(svc.0, None) }
                .map_err(|_| "Não foi possível iniciar o serviço".to_string())?;
        }
        Ok(())
    }

    pub fn show_file_properties(path: &str) {
        if path.is_empty() {
            return;
        }
        use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW};
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
        let verb: Vec<u16> = "properties".encode_utf16().chain(std::iter::once(0)).collect();
        let file: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            nShow: SW_SHOW.0,
            ..Default::default()
        };
        // SAFETY: `verb` and `file` outlive the synchronous `ShellExecuteExW` call.
        let _ = unsafe { ShellExecuteExW(&mut info) };
    }

    pub fn run_new_task_elevated(command_line: &str, as_admin: bool) {
        let trimmed = command_line.trim();
        if trimmed.is_empty() {
            return;
        }
        if !as_admin {
            run_new_task(trimmed);
            return;
        }
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let (exe, args) = match trimmed.split_once(char::is_whitespace) {
            Some((e, a)) => (e.trim(), a.trim()),
            None => (trimmed, ""),
        };
        let verb: Vec<u16> = "runas".encode_utf16().chain(std::iter::once(0)).collect();
        let file: Vec<u16> = exe.encode_utf16().chain(std::iter::once(0)).collect();
        let params: Vec<u16> = args.encode_utf16().chain(std::iter::once(0)).collect();
        let params_ptr = if args.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(params.as_ptr())
        };
        // SAFETY: Strings are null-terminated UTF-16 and outlive `ShellExecuteW`.
        unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(file.as_ptr()),
                params_ptr,
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    pub fn terminate_process_by_pid(pid: u32) -> bool {
        use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
        // SAFETY: Requesting only PROCESS_TERMINATE for the target PID.
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }) else {
            return false;
        };
        // SAFETY: `handle` is valid and owned by this function.
        let ok = unsafe { TerminateProcess(handle, 1) }.is_ok();
        // SAFETY: Closing our owned handle.
        let _ = unsafe { CloseHandle(handle) };
        ok
    }

    fn filetime_to_u64(ft: FILETIME) -> u64 {
        ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
    }

    pub struct CpuTimesSampler {
        prev_idle: u64,
        prev_kernel: u64,
        prev_user: u64,
    }

    impl CpuTimesSampler {
        pub fn new() -> Self {
            let (idle, kernel, user) = Self::read_times().unwrap_or((0, 0, 0));
            Self {
                prev_idle: idle,
                prev_kernel: kernel,
                prev_user: user,
            }
        }

        fn read_times() -> Option<(u64, u64, u64)> {
            use windows::Win32::System::Threading::GetSystemTimes;
            let mut idle = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            // SAFETY: Pointers are valid stack-allocated FILETIME structs.
            unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
            Some((
                filetime_to_u64(idle),
                filetime_to_u64(kernel),
                filetime_to_u64(user),
            ))
        }

        pub fn sample_usage(&mut self) -> f32 {
            let Some((idle, kernel, user)) = Self::read_times() else {
                return 0.0;
            };
            let d_idle = idle.saturating_sub(self.prev_idle);
            let d_kernel = kernel.saturating_sub(self.prev_kernel);
            let d_user = user.saturating_sub(self.prev_user);
            self.prev_idle = idle;
            self.prev_kernel = kernel;
            self.prev_user = user;

            let total = d_kernel.saturating_add(d_user);
            if total == 0 {
                return 0.0;
            }
            let busy = total.saturating_sub(d_idle);
            ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
        }
    }

    pub fn enumerate_gpus() -> Vec<GpuInfo> {
        let mut gpus = Vec::new();
        // SAFETY: Creating a DXGI 1.1 factory is safe and returns a COM interface owned by `factory`.
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return gpus;
        };
        let mut i = 0u32;
        // SAFETY: Enumerating adapters with increasing index until DXGI_ERROR_NOT_FOUND.
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
            i += 1;
            // SAFETY: Reading adapter description from valid IDXGIAdapter1.
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                continue;
            }
            let len = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..len])
                .trim()
                .to_string();
            gpus.push(GpuInfo {
                name,
                dedicated_vram_bytes: desc.DedicatedVideoMemory as u64,
                shared_mem_bytes: desc.SharedSystemMemory as u64,
            });
        }
        gpus
    }

    pub struct GpuUsageSampler {
        query: isize,
        counter: isize,
    }

    impl Drop for GpuUsageSampler {
        fn drop(&mut self) {
            if self.query != 0 {
                use windows::Win32::System::Performance::{PdhCloseQuery, PDH_HQUERY};
                // SAFETY: `self.query` was opened by PdhOpenQueryW and is owned exclusively by this struct.
                let _ = unsafe { PdhCloseQuery(PDH_HQUERY(self.query as *mut core::ffi::c_void)) };
            }
        }
    }

    impl GpuUsageSampler {
        pub fn new() -> Self {
            use windows::Win32::System::Performance::{
                PdhAddEnglishCounterW, PdhCollectQueryData, PdhOpenQueryW, PDH_HCOUNTER, PDH_HQUERY,
            };
            let mut query = PDH_HQUERY::default();
            // SAFETY: Opening a local PDH query with null data source.
            if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
                return Self { query: 0, counter: 0 };
            }
            let path: Vec<u16> = r"\GPU Engine(*engtype_3D)\Utilization Percentage"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut counter = PDH_HCOUNTER::default();
            // SAFETY: `query` is valid and `path` is null-terminated UTF-16.
            if unsafe { PdhAddEnglishCounterW(query, PCWSTR(path.as_ptr()), 0, &mut counter) } != 0
            {
                // SAFETY: Closing our opened query on counter failure.
                let _ = unsafe { windows::Win32::System::Performance::PdhCloseQuery(query) };
                return Self { query: 0, counter: 0 };
            }
            // SAFETY: Initial baseline sample.
            let _ = unsafe { PdhCollectQueryData(query) };
            Self {
                query: query.0 as isize,
                counter: counter.0 as isize,
            }
        }

        pub fn sample_percent(&mut self) -> (f32, HashMap<u32, f32>) {
            let mut per_pid: HashMap<u32, f32> = HashMap::new();
            if self.query == 0 || self.counter == 0 {
                return (0.0, per_pid);
            }
            use windows::Win32::System::Performance::{
                PdhCollectQueryData, PdhGetFormattedCounterArrayW, PDH_FMT_COUNTERVALUE_ITEM_W,
                PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
            };
            let query = PDH_HQUERY(self.query as *mut core::ffi::c_void);
            let counter = PDH_HCOUNTER(self.counter as *mut core::ffi::c_void);

            // SAFETY: Collecting data on our owned PDH query.
            if unsafe { PdhCollectQueryData(query) } != 0 {
                return (0.0, per_pid);
            }
            let mut buf_size = 0u32;
            let mut item_count = 0u32;
            // SAFETY: First call queries required buffer size.
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    counter,
                    PDH_FMT_DOUBLE,
                    &mut buf_size,
                    &mut item_count,
                    None,
                )
            };
            if status != PDH_MORE_DATA || buf_size == 0 {
                return (0.0, per_pid);
            }
            let struct_size = std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            let cap = (buf_size as usize).div_ceil(struct_size).max(1);
            let mut items = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); cap];
            // SAFETY: `items` has at least `buf_size` bytes of writable storage.
            let status2 = unsafe {
                PdhGetFormattedCounterArrayW(
                    counter,
                    PDH_FMT_DOUBLE,
                    &mut buf_size,
                    &mut item_count,
                    Some(items.as_mut_ptr()),
                )
            };
            if status2 != 0 {
                return (0.0, per_pid);
            }
            let count = (item_count as usize).min(items.len());
            let mut sum = 0.0f64;
            for item in &items[..count] {
                if item.FmtValue.CStatus == 0 {
                    // SAFETY: `FmtValue.CStatus == 0` guarantees `doubleValue` is active in the union.
                    let val = unsafe { item.FmtValue.Anonymous.doubleValue };
                    if val.is_finite() && val > 0.0 {
                        sum += val;
                        if !item.szName.is_null() {
                            // SAFETY: PDH guarantees `szName` is a null-terminated UTF-16 string.
                            if let Ok(inst) = unsafe { item.szName.to_string() } {
                                if let Some(rest) = inst.strip_prefix("pid_") {
                                    if let Some((pid_str, _)) = rest.split_once('_') {
                                        if let Ok(pid) = pid_str.parse::<u32>() {
                                            *per_pid.entry(pid).or_insert(0.0) += val as f32;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            for v in per_pid.values_mut() {
                *v = v.clamp(0.0, 100.0);
            }
            (sum.clamp(0.0, 100.0) as f32, per_pid)
        }
    }

    pub fn extract_exe_icon_rgba(exe_path: &str) -> Option<(usize, usize, Vec<u8>)> {
        if exe_path.is_empty() {
            return None;
        }
        use windows::Win32::Graphics::Gdi::{
            DeleteObject, GetDC, GetDIBits, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
            DIB_RGB_COLORS, HGDIOBJ,
        };
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
        use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

        // SAFETY: Initialize COM STA on worker thread so Shell icon extraction works for all EXEs/UWP apps.
        let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        struct ComGuard(bool);
        impl Drop for ComGuard {
            fn drop(&mut self) {
                if self.0 {
                    // SAFETY: Paired with successful CoInitializeEx on the same thread.
                    unsafe { CoUninitialize() };
                }
            }
        }
        let _com_guard = ComGuard(com_ok);

        let wide: Vec<u16> = exe_path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sfi = SHFILEINFOW::default();
        // SAFETY: `wide` is null-terminated UTF-16 and `sfi` is properly sized.
        let ok = unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                Default::default(),
                Some(&mut sfi),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            )
        };
        if ok == 0 || sfi.hIcon.is_invalid() {
            return None;
        }

        let hicon = sfi.hIcon;
        let mut icon_info = ICONINFO::default();
        // SAFETY: `hicon` is valid and `icon_info` is stack-allocated.
        let info_ok = unsafe { GetIconInfo(hicon, &mut icon_info) }.is_ok();
        // SAFETY: `hicon` is no longer needed after `GetIconInfo`.
        let _ = unsafe { DestroyIcon(hicon) };
        if !info_ok {
            return None;
        }

        let size: usize = 32;
        let mut rgba_out = None;
        if !icon_info.hbmColor.is_invalid() {
            // SAFETY: Acquiring screen DC for `GetDIBits`.
            let hdc = unsafe { GetDC(None) };
            if !hdc.is_invalid() {
                let mut bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: size as i32,
                        biHeight: -(size as i32),
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bgra = vec![0u8; size * size * 4];
                // SAFETY: `bgra` has exact size for 32x32 32-bit pixels.
                let lines = unsafe {
                    GetDIBits(
                        hdc,
                        icon_info.hbmColor,
                        0,
                        size as u32,
                        Some(bgra.as_mut_ptr().cast()),
                        &mut bmi,
                        DIB_RGB_COLORS,
                    )
                };
                let mut mask_bgra = vec![0u8; size * size * 4];
                let has_mask = if !icon_info.hbmMask.is_invalid() {
                    // SAFETY: `mask_bgra` has exact size for 32x32 32-bit pixels.
                    unsafe {
                        GetDIBits(
                            hdc,
                            icon_info.hbmMask,
                            0,
                            size as u32,
                            Some(mask_bgra.as_mut_ptr().cast()),
                            &mut bmi,
                            DIB_RGB_COLORS,
                        ) > 0
                    }
                } else {
                    false
                };
                // SAFETY: Releasing screen DC.
                let _ = unsafe { ReleaseDC(None, hdc) };

                if lines > 0 {
                    let any_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);
                    let mut rgba = Vec::with_capacity(bgra.len());
                    for (px, mpx) in bgra.chunks_exact(4).zip(mask_bgra.chunks_exact(4)) {
                        let a = if any_alpha {
                            px[3]
                        } else if has_mask && mpx[0] > 128 {
                            0
                        } else {
                            255
                        };
                        rgba.extend_from_slice(&[px[2], px[1], px[0], a]);
                    }
                    rgba_out = Some((size, size, rgba));
                }
            }
        }

        if !icon_info.hbmColor.is_invalid() {
            // SAFETY: Cleaning up GDI bitmap owned by `ICONINFO`.
            let _ = unsafe { DeleteObject(HGDIOBJ(icon_info.hbmColor.0)) };
        }
        if !icon_info.hbmMask.is_invalid() {
            // SAFETY: Cleaning up GDI mask bitmap owned by `ICONINFO`.
            let _ = unsafe { DeleteObject(HGDIOBJ(icon_info.hbmMask.0)) };
        }
        rgba_out
    }

    #[repr(C)]
    struct NtUnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }

    #[repr(C)]
    struct SystemProcessInformation {
        next_entry_offset: u32,
        number_of_threads: u32,
        working_set_private_size: i64,
        hard_fault_count: u32,
        number_of_threads_high_watermark: u32,
        cycle_time: u64,
        create_time: i64,
        user_time: i64,
        kernel_time: i64,
        image_name: NtUnicodeString,
        base_priority: i32,
        unique_process_id: usize,
        inherited_from_unique_process_id: usize,
        handle_count: u32,
        session_id: u32,
        unique_process_key: usize,
        peak_virtual_size: usize,
        virtual_size: usize,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_page_count: usize,
        read_operation_count: i64,
        write_operation_count: i64,
        other_operation_count: i64,
        read_transfer_count: i64,
        write_transfer_count: i64,
        other_transfer_count: i64,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(
            system_information_class: u32,
            system_information: *mut core::ffi::c_void,
            system_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    pub fn query_all_processes_fast(buf: &mut Vec<u8>) -> Vec<RawProcessSample> {
        const SYSTEM_PROCESS_INFORMATION: u32 = 5;
        const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;

        if buf.len() < 262_144 {
            buf.resize(262_144, 0);
        }

        let mut ret_len: u32 = 0;
        loop {
            // SAFETY: `buf` is a valid writable byte buffer of `buf.len()` bytes.
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_PROCESS_INFORMATION,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut ret_len,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                let next_len = (ret_len as usize).saturating_add(65_536).max(buf.len() * 2);
                buf.resize(next_len, 0);
                continue;
            }
            if status < 0 {
                return Vec::new();
            }
            break;
        }

        let mut out = Vec::with_capacity(256);
        let mut offset = 0usize;
        let struct_size = std::mem::size_of::<SystemProcessInformation>();

        while offset + struct_size <= buf.len() {
            // SAFETY: `offset + struct_size <= buf.len()` and `NtQuerySystemInformation` wrote aligned entries.
            let info = unsafe {
                &*(buf.as_ptr().add(offset) as *const SystemProcessInformation)
            };
            let pid = info.unique_process_id as u32;
            if pid != 0 {
                let name = if !info.image_name.buffer.is_null() && info.image_name.length > 0 {
                    let u16_len = (info.image_name.length as usize) / 2;
                    // SAFETY: `image_name.buffer` points to `u16_len` UTF-16 code units inside `buf`.
                    let slice = unsafe { std::slice::from_raw_parts(info.image_name.buffer, u16_len) };
                    String::from_utf16_lossy(slice)
                } else if pid == 4 {
                    "System".to_string()
                } else {
                    format!("PID {pid}")
                };

                let parent = info.inherited_from_unique_process_id as u32;
                let parent_pid = if parent != 0 { Some(parent) } else { None };
                let cpu_time_100ns = (info.kernel_time.max(0) as u64)
                    .saturating_add(info.user_time.max(0) as u64);
                let memory_bytes = if info.working_set_private_size > 0 {
                    info.working_set_private_size as u64
                } else {
                    info.working_set_size as u64
                };

                out.push(RawProcessSample {
                    pid,
                    parent_pid,
                    name,
                    cpu_time_100ns,
                    memory_bytes,
                    read_bytes: info.read_transfer_count.max(0) as u64,
                    write_bytes: info.write_transfer_count.max(0) as u64,
                });
            }

            if info.next_entry_offset == 0 {
                break;
            }
            offset = offset.saturating_add(info.next_entry_offset as usize);
        }
        out
    }

    pub fn query_process_exe_path(pid: u32) -> String {
        use windows::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
            PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: Requesting minimal query-limited access for target PID.
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        // SAFETY: `handle` is valid and `buf` has capacity `len`.
        let ok = unsafe {
            QueryFullProcessImageNameW(handle, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len)
        }
        .is_ok();
        // SAFETY: Closing owned handle.
        let _ = unsafe { CloseHandle(handle) };
        if ok && len > 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn visible_window_pids() -> HashSet<u32> {
        HashSet::new()
    }
    pub fn system_performance_counts() -> PerformanceCounts {
        PerformanceCounts::default()
    }
    pub fn enumerate_services() -> Vec<ServiceEntry> {
        Vec::new()
    }
    pub fn enumerate_startup_items() -> Vec<StartupEntry> {
        Vec::new()
    }
    pub fn terminate_process_by_pid(_pid: u32) -> bool {
        false
    }
    pub struct CpuTimesSampler;
    impl CpuTimesSampler {
        pub fn new() -> Self {
            Self
        }
        pub fn sample_usage(&mut self) -> f32 {
            0.0
        }
    }
    pub fn enumerate_gpus() -> Vec<GpuInfo> {
        Vec::new()
    }
    pub struct GpuUsageSampler;
    impl GpuUsageSampler {
        pub fn new() -> Self {
            Self
        }
    pub fn sample_percent(&mut self) -> (f32, HashMap<u32, f32>) {
            (0.0, HashMap::new())
        }
    }
    pub fn extract_exe_icon_rgba(_exe_path: &str) -> Option<(usize, usize, Vec<u8>)> {
        None
    }
    pub fn set_startup_enabled(_name: &str, _is_system: bool, _enabled: bool) -> Result<(), String> {
        Err("Somente Windows".to_string())
    }
    pub fn set_process_priority(_pid: u32, _priority: ProcessPriority) -> bool {
        false
    }
    pub fn get_process_affinity(_pid: u32) -> Option<(usize, usize)> {
        None
    }
    pub fn set_process_affinity(_pid: u32, _mask: usize) -> bool {
        false
    }
    pub fn control_service(_name: &str, _action: ServiceAction) -> Result<(), String> {
        Err("Somente Windows".to_string())
    }
    pub fn show_file_properties(_path: &str) {}
    pub fn run_new_task_elevated(command_line: &str, _as_admin: bool) {
        run_new_task(command_line);
    }
    pub fn query_all_processes_fast(_buf: &mut Vec<u8>) -> Vec<RawProcessSample> {
        Vec::new()
    }
    pub fn query_process_exe_path(_pid: u32) -> String {
        String::new()
    }
}

pub use imp::{
    control_service, enumerate_gpus, enumerate_services, enumerate_startup_items,
    extract_exe_icon_rgba, get_process_affinity, query_all_processes_fast,
    query_process_exe_path, run_new_task_elevated, set_process_affinity, set_process_priority,
    set_startup_enabled, show_file_properties, system_performance_counts,
    terminate_process_by_pid, visible_window_pids, CpuTimesSampler, GpuUsageSampler,
};

pub fn restart_explorer() {
    let _ = Command::new("taskkill")
        .args(["/F", "/IM", "explorer.exe"])
        .output();
    let _ = Command::new("explorer.exe").spawn();
}

pub fn launch_resource_monitor() {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        let file: Vec<u16> = "resmon.exe\0".encode_utf16().collect();
        // SAFETY: Null-terminated UTF-16 strings passed to `ShellExecuteW`.
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            let _ = Command::new(r"C:\Windows\System32\perfmon.exe")
                .arg("/res")
                .spawn();
        }
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("perfmon.exe").arg("/res").spawn();
    }
}

pub fn get_ctrl_shift_esc_replaced() -> bool {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{
            RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
            REG_VALUE_TYPE,
        };
        let subkey: Vec<u16> =
            "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Image File Execution Options\\taskmgr.exe\0"
                .encode_utf16()
                .collect();
        let mut hkey = HKEY::default();
        // SAFETY: Opening read-only IFEO key for taskmgr.exe.
        if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(subkey.as_ptr()), Some(0), KEY_READ, &mut hkey) }.is_err() {
            return false;
        }
        let val_name: Vec<u16> = "Debugger\0".encode_utf16().collect();
        let mut ty = REG_VALUE_TYPE::default();
        let mut buf = [0u16; 512];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: `hkey` is open and `buf` has capacity `bytes`.
        let ok = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(val_name.as_ptr()),
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        }
        .is_ok();
        // SAFETY: Closing opened registry key.
        let _ = unsafe { RegCloseKey(hkey) };
        if ok && bytes >= 2 {
            let len = (bytes as usize / 2).min(buf.len());
            let s = String::from_utf16_lossy(&buf[..len])
                .trim_end_matches('\0')
                .to_lowercase();
            return s.contains("larpmanager");
        }
        false
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn set_ctrl_shift_esc_replaced(enabled: bool) -> Result<bool, String> {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

        let key = r#"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe"#;
        let exe = std::env::current_exe()
            .map_err(|e| format!("Falha ao localizar executável: {e}"))?;
        let exe_str = exe.to_string_lossy();

        let args = if enabled {
            format!(r#"add "{key}" /v Debugger /t REG_SZ /d "\"{exe_str}\"" /f"#)
        } else {
            format!(r#"delete "{key}" /v Debugger /f"#)
        };

        let verb: Vec<u16> = "runas\0".encode_utf16().collect();
        let file: Vec<u16> = "reg.exe\0".encode_utf16().collect();
        let params: Vec<u16> = args.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: Launching reg.exe elevated via UAC to set/remove IFEO Debugger value without modifying Taskmgr.exe.
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR(params.as_ptr()),
                PCWSTR::null(),
                SW_HIDE,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err("Permissão de administrador cancelada ou negada.".to_string());
        }
        Ok(enabled)
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err("Disponível apenas no Windows.".to_string())
    }
}

pub fn launch_services_msc() {
    let _ = Command::new("cmd").args(["/C", "start", "services.msc"]).spawn();
}

pub fn run_new_task(command_line: &str) {
    let trimmed = command_line.trim();
    if trimmed.is_empty() {
        return;
    }
    let _ = Command::new("cmd").args(["/C", "start", "", trimmed]).spawn();
}

pub fn open_file_location(path: &str) {
    if path.is_empty() {
        return;
    }
    let _ = Command::new("explorer.exe")
        .arg(format!("/select,{path}"))
        .spawn();
}

/// Extracts the embedded `WebView2Loader.dll` into `%LOCALAPPDATA%\LarpManager\` (if missing)
/// and pre-loads it via `LoadLibraryW` / `SetDllDirectoryW` so the delay-loaded import
/// resolves cleanly even when `LarpManager.exe` is distributed as a single standalone file.
pub fn ensure_embedded_webview2_loader(dll_bytes: &[u8]) {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::System::LibraryLoader::LoadLibraryW;

        let Some(base) = std::env::var_os("LOCALAPPDATA") else {
            return;
        };
        let dir = std::path::PathBuf::from(base).join("LarpManager");
        let _ = std::fs::create_dir_all(&dir);
        let dll_path = dir.join("WebView2Loader.dll");

        let needs_write = match std::fs::metadata(&dll_path) {
            Ok(meta) => meta.len() != dll_bytes.len() as u64,
            Err(_) => true,
        };
        if needs_write {
            let _ = std::fs::write(&dll_path, dll_bytes);
        }

        let wide: Vec<u16> = dll_path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is a valid null-terminated UTF-16 path to our extracted WebView2Loader.dll.
        let _ = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) };
    }
    #[cfg(not(windows))]
    {
        let _ = dll_bytes;
    }
}

/// Acquires single-instance ownership or wakes the already-running LarpManager instance.
/// Returns `Some(wake_event_raw)` if this is the primary instance, or `None` if an existing
/// instance was signaled to wake up immediately.
pub fn try_acquire_single_instance() -> Option<isize> {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent};

        let mutex_name: Vec<u16> = "Local\\LarpManagerSingleInstance_v1\0"
            .encode_utf16()
            .collect();
        let event_name: Vec<u16> = "Local\\LarpManagerWakeEvent_v1\0"
            .encode_utf16()
            .collect();

        // SAFETY: Creating/opening named auto-reset event and named mutex in current session namespace.
        unsafe {
            let wake_ev = CreateEventW(None, false, false, PCWSTR(event_name.as_ptr())).ok()?;
            let _mutex = CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = SetEvent(wake_ev);
                return None;
            }
            // Keep `_mutex` alive for process lifetime so single-instance lock persists until exit.
            let _ = _mutex;
            Some(wake_ev.0 as isize)
        }
    }
    #[cfg(not(windows))]
    {
        Some(0)
    }
}

/// Blocks on the named wake event (0% CPU kernel wait) until a second launch signals us.
pub fn wait_for_wake_signal(event_raw: isize) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{WaitForSingleObject, INFINITE};
        if event_raw == 0 {
            return false;
        }
        let h = HANDLE(event_raw as *mut core::ffi::c_void);
        // SAFETY: `h` is a valid event handle created in `try_acquire_single_instance` for process lifetime.
        unsafe { WaitForSingleObject(h, INFINITE) == WAIT_OBJECT_0 }
    }
    #[cfg(not(windows))]
    {
        let _ = event_raw;
        false
    }
}

/// Measures the real kernel-creation-to-visible-window startup time (in ms) of a newly
/// launched `Taskmgr.exe` process.
pub fn measure_taskmgr_startup_ms(pid: u32) -> Option<f64> {
    #[cfg(windows)]
    {
        use std::time::{Duration, Instant};
        use windows::Win32::Foundation::{CloseHandle, FILETIME};
        use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
        use windows::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        // SAFETY: Opening process with query-limited rights to read its kernel creation timestamp.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: `handle` is valid and all 4 FILETIME pointers are stack-allocated.
        let ok = unsafe {
            GetProcessTimes(
                handle,
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        }
        .is_ok();
        // SAFETY: Closing owned process handle.
        let _ = unsafe { CloseHandle(handle) };
        if !ok {
            return None;
        }

        let creation_100ns =
            ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if visible_window_pids().contains(&pid) {
                // SAFETY: Reading current UTC system FILETIME.
                let now_ft = unsafe { GetSystemTimeAsFileTime() };
                let now_100ns =
                    ((now_ft.dwHighDateTime as u64) << 32) | (now_ft.dwLowDateTime as u64);
                if now_100ns > creation_100ns {
                    let ms = (now_100ns - creation_100ns) as f64 / 10_000.0;
                    if (15.0..15_000.0).contains(&ms) {
                        return Some(ms);
                    }
                }
                return None;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        None
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}
