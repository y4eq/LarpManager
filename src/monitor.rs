use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{mpsc, Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, Networks, RefreshKind, System};
use tauri::{AppHandle, Emitter};

use crate::win32::{
    control_service, enumerate_gpus, enumerate_services, enumerate_startup_items,
    measure_taskmgr_startup_ms, query_all_processes_fast, query_process_exe_path,
    set_process_affinity, set_process_priority, set_startup_enabled, system_performance_counts,
    terminate_process_by_pid, visible_window_pids, CpuTimesSampler, GpuInfo, GpuUsageSampler,
    PerformanceCounts, ProcessPriority, ServiceAction, ServiceEntry, StartupEntry,
};

pub const HISTORY_LEN: usize = 60;

#[derive(Clone, Debug, Serialize)]
pub struct ProcessItem {
    pub pid: u32,
    pub parent_pid: Option<u32>,
    pub name: String,
    pub exe_path: String,
    pub user: String,
    pub status: String,
    pub cpu_percent: f32,
    pub gpu_percent: f32,
    pub memory_bytes: u64,
    pub disk_bps: u64,
    pub is_app: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiskSummary {
    pub name: String,
    pub kind: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub active_percent: f32,
    pub history: VecDeque<f32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NetworkSummary {
    pub name: String,
    pub ipv4: String,
    pub send_kbps: f64,
    pub recv_kbps: f64,
    pub history: VecDeque<f32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AppHistoryItem {
    pub name: String,
    pub cpu_seconds: f64,
    pub disk_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct UserSummary {
    pub user: String,
    pub process_count: usize,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    pub disk_bps: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshSpeed {
    High,
    Normal,
    Low,
    Paused,
}

impl RefreshSpeed {
    pub fn interval(self) -> Option<Duration> {
        match self {
            Self::High => Some(Duration::from_millis(500)),
            Self::Normal => Some(Duration::from_millis(1000)),
            Self::Low => Some(Duration::from_millis(4000)),
            Self::Paused => None,
        }
    }
}

#[derive(Clone, Serialize)]
pub struct MonitorSnapshot {
    pub cpu_brand: String,
    pub cpu_usage: f32,
    pub cpu_freq_ghz: f32,
    pub physical_cores: usize,
    pub logical_cores: usize,
    pub total_memory: u64,
    pub used_memory: u64,
    pub disk_read_bps: u64,
    pub disk_write_bps: u64,
    pub total_net_bps: u64,
    pub gpu_usage: f32,
    pub uptime_seconds: u64,
    pub perf_counts: PerformanceCounts,

    pub cpu_history: VecDeque<f32>,
    pub per_core_history: Vec<VecDeque<f32>>,
    pub mem_history: VecDeque<f32>,
    pub gpu_history: VecDeque<f32>,
    pub disk_summaries: Vec<DiskSummary>,
    pub net_summaries: Vec<NetworkSummary>,
    pub gpus: Vec<GpuInfo>,

    pub processes: Vec<ProcessItem>,
    pub services: Vec<ServiceEntry>,
    pub startup_items: Vec<StartupEntry>,
    pub app_history_list: Vec<AppHistoryItem>,
    pub user_summaries: Vec<UserSummary>,
}

impl MonitorSnapshot {
    pub fn fast_initial() -> Self {
        let mut nt_buf = Vec::with_capacity(262_144);
        let samples = query_all_processes_fast(&mut nt_buf);
        let visible_pids = visible_window_pids();
        let perf_counts = system_performance_counts();
        let current_user = std::env::var("USERNAME").unwrap_or_else(|_| "USER".to_string());

        let (total_memory, used_memory) = {
            #[cfg(windows)]
            {
                use windows::Win32::System::SystemInformation::{
                    GlobalMemoryStatusEx, MEMORYSTATUSEX,
                };
                let mut ms = MEMORYSTATUSEX {
                    dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
                    ..Default::default()
                };
                // SAFETY: `ms` is properly initialized with `dwLength`.
                if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_ok() {
                    (
                        ms.ullTotalPhys,
                        ms.ullTotalPhys.saturating_sub(ms.ullAvailPhys),
                    )
                } else {
                    (0, 0)
                }
            }
            #[cfg(not(windows))]
            {
                (0, 0)
            }
        };

        let mut processes = Vec::with_capacity(samples.len());
        for s in samples {
            let is_app = visible_pids.contains(&s.pid);
            let exe_path = if is_app {
                query_process_exe_path(s.pid)
            } else {
                String::new()
            };
            processes.push(ProcessItem {
                pid: s.pid,
                parent_pid: s.parent_pid,
                name: s.name,
                exe_path,
                user: if is_app {
                    current_user.clone()
                } else {
                    "SISTEMA".to_string()
                },
                status: "Em execução".to_string(),
                cpu_percent: 0.0,
                gpu_percent: 0.0,
                memory_bytes: s.memory_bytes,
                disk_bps: 0,
                is_app,
            });
        }

        let logical_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);

        Self {
            cpu_brand: String::new(),
            cpu_usage: 0.0,
            cpu_freq_ghz: 0.0,
            physical_cores: logical_cores,
            logical_cores,
            total_memory,
            used_memory,
            disk_read_bps: 0,
            disk_write_bps: 0,
            total_net_bps: 0,
            gpu_usage: 0.0,
            uptime_seconds: 0,
            perf_counts,
            cpu_history: VecDeque::from(vec![0.0; HISTORY_LEN]),
            per_core_history: Vec::new(),
            mem_history: VecDeque::from(vec![0.0; HISTORY_LEN]),
            gpu_history: VecDeque::from(vec![0.0; HISTORY_LEN]),
            disk_summaries: Vec::new(),
            net_summaries: Vec::new(),
            gpus: Vec::new(),
            processes,
            services: Vec::new(),
            startup_items: Vec::new(),
            app_history_list: Vec::new(),
            user_summaries: Vec::new(),
        }
    }
}

pub enum MonitorCommand {
    RefreshNow,
    RefreshServices,
    ClearAppHistory,
    KillProcess(u32),
    KillProcessTree(u32),
    SetPriority(u32, ProcessPriority),
    SetAffinity(u32, usize),
    ControlService(String, ServiceAction),
    SetStartupEnabled {
        name: String,
        is_system: bool,
        enabled: bool,
    },
    SetPollingFlags {
        collect_gpu: bool,
        collect_per_core: bool,
    },
    SetSpeed(RefreshSpeed),
    Shutdown,
}

pub struct MonitorHandle {
    snapshot: Arc<RwLock<Arc<MonitorSnapshot>>>,
    cmd_tx: mpsc::Sender<MonitorCommand>,
    worker: Option<thread::JoinHandle<()>>,
}

impl MonitorHandle {
    pub fn start(
        app: AppHandle,
        on_taskmgr_measured: Arc<dyn Fn(f64) + Send + Sync>,
    ) -> Result<Self, sysinfo::Error> {
        // Populate all live processes in ~2ms via 1 NtQuerySystemInformation syscall
        // so frame #1 of WebView2 ALREADY displays every process with 0 delay!
        let initial_snap = Arc::new(MonitorSnapshot::fast_initial());
        let snapshot = Arc::new(RwLock::new(initial_snap));
        let toast_clone = Arc::new(Mutex::new(None));
        let (cmd_tx, cmd_rx) = mpsc::channel::<MonitorCommand>();

        let snap_clone = Arc::clone(&snapshot);

        let worker = thread::spawn(move || {
            let Ok(mut engine) = MonitorEngine::new(on_taskmgr_measured) else {
                return;
            };
            let first_snap = Arc::new(engine.build_snapshot());
            if let Ok(mut w) = snap_clone.write() {
                *w = Arc::clone(&first_snap);
            }
            let _ = app.emit("monitor-snapshot", &*first_snap);

            // Load heavier secondary metadata (GPUs, Services, Startup) AFTER processes are already on screen
            engine.populate_deferred_metadata();
            let meta_snap = Arc::new(engine.build_snapshot());
            if let Ok(mut w) = snap_clone.write() {
                *w = Arc::clone(&meta_snap);
            }
            let _ = app.emit("monitor-snapshot", &*meta_snap);

            let mut speed = RefreshSpeed::Normal;

            loop {
                let wait = speed.interval().unwrap_or(Duration::from_millis(500));

                match cmd_rx.recv_timeout(wait) {
                    Ok(cmd) => {
                        let mut should_exit = false;
                        let mut dirty = false;
                        Self::handle_cmd(
                            cmd,
                            &mut engine,
                            &mut speed,
                            &toast_clone,
                            &mut should_exit,
                            &mut dirty,
                        );
                        while let Ok(more) = cmd_rx.try_recv() {
                            Self::handle_cmd(
                                more,
                                &mut engine,
                                &mut speed,
                                &toast_clone,
                                &mut should_exit,
                                &mut dirty,
                            );
                        }
                        if should_exit {
                            break;
                        }
                        if let Some(msg) = toast_clone.lock().ok().and_then(|mut g| g.take()) {
                            let _ = app.emit("monitor-toast", msg);
                        }
                        if dirty {
                            let new_snap = Arc::new(engine.build_snapshot());
                            if let Ok(mut w) = snap_clone.write() {
                                *w = Arc::clone(&new_snap);
                            }
                            let _ = app.emit("monitor-snapshot", &*new_snap);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if speed == RefreshSpeed::Paused {
                            continue;
                        }
                        engine.refresh_tick();
                        let new_snap = Arc::new(engine.build_snapshot());
                        if let Ok(mut w) = snap_clone.write() {
                            *w = Arc::clone(&new_snap);
                        }
                        let _ = app.emit("monitor-snapshot", &*new_snap);
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        Ok(Self {
            snapshot,
            cmd_tx,
            worker: Some(worker),
        })
    }

    fn handle_cmd(
        cmd: MonitorCommand,
        engine: &mut MonitorEngine,
        speed: &mut RefreshSpeed,
        toast_lock: &Arc<Mutex<Option<String>>>,
        should_exit: &mut bool,
        dirty: &mut bool,
    ) {
        match cmd {
            MonitorCommand::RefreshNow => {
                engine.refresh_tick();
                *dirty = true;
            }
            MonitorCommand::RefreshServices => {
                engine.refresh_services_and_startup();
                *dirty = true;
            }
            MonitorCommand::ClearAppHistory => {
                engine.app_history.clear();
                *dirty = true;
            }
            MonitorCommand::KillProcess(pid) => {
                let killed = engine.kill_process(pid);
                if let Ok(mut t) = toast_lock.lock() {
                    *t = Some(if killed {
                        format!("Processo {pid} finalizado.")
                    } else {
                        format!("Sem permissão para finalizar PID {pid}.")
                    });
                }
                if killed {
                    engine.refresh_tick();
                }
                *dirty = true;
            }
            MonitorCommand::KillProcessTree(pid) => {
                let count = engine.kill_process_tree(pid);
                if let Ok(mut t) = toast_lock.lock() {
                    *t = Some(if count > 0 {
                        format!("Árvore de processos finalizada ({count} encerrado(s)).")
                    } else {
                        format!("Sem permissão para finalizar árvore do PID {pid}.")
                    });
                }
                if count > 0 {
                    engine.refresh_tick();
                }
                *dirty = true;
            }
            MonitorCommand::SetPriority(pid, priority) => {
                let ok = set_process_priority(pid, priority);
                if let Ok(mut t) = toast_lock.lock() {
                    *t = Some(if ok {
                        format!("Prioridade de {pid} alterada para {}.", priority.label())
                    } else {
                        format!("Sem permissão para alterar prioridade do PID {pid}.")
                    });
                }
            }
            MonitorCommand::SetAffinity(pid, mask) => {
                let ok = set_process_affinity(pid, mask);
                if let Ok(mut t) = toast_lock.lock() {
                    *t = Some(if ok {
                        format!("Afinidade de CPU do PID {pid} atualizada.")
                    } else {
                        format!("Sem permissão para alterar afinidade do PID {pid}.")
                    });
                }
            }
            MonitorCommand::ControlService(name, action) => {
                let res = control_service(&name, action);
                if let Ok(mut t) = toast_lock.lock() {
                    *t = Some(match res {
                        Ok(()) => format!("Serviço '{name}' atualizado."),
                        Err(e) => e,
                    });
                }
                engine.refresh_services_and_startup();
                *dirty = true;
            }
            MonitorCommand::SetStartupEnabled {
                name,
                is_system,
                enabled,
            } => {
                let res = set_startup_enabled(&name, is_system, enabled);
                if let Ok(mut t) = toast_lock.lock() {
                    *t = Some(match res {
                        Ok(()) => format!(
                            "Inicialização '{name}' {}.",
                            if enabled { "habilitada" } else { "desabilitada" }
                        ),
                        Err(e) => e,
                    });
                }
                engine.refresh_services_and_startup();
                *dirty = true;
            }
            MonitorCommand::SetPollingFlags {
                collect_gpu,
                collect_per_core,
            } => {
                let gpu_turned_on = collect_gpu && !engine.collect_gpu;
                engine.collect_gpu = collect_gpu;
                engine.collect_per_core = collect_per_core;
                if gpu_turned_on {
                    engine.refresh_tick();
                    *dirty = true;
                }
            }
            MonitorCommand::SetSpeed(new_speed) => {
                *speed = new_speed;
            }
            MonitorCommand::Shutdown => {
                *should_exit = true;
            }
        }
    }

    pub fn snapshot(&self) -> Arc<MonitorSnapshot> {
        self.snapshot
            .read()
            .map(|r| Arc::clone(&*r))
            .unwrap_or_else(|e| Arc::clone(&*e.into_inner()))
    }

    pub fn send(&self, cmd: MonitorCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
}

impl Drop for MonitorHandle {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(MonitorCommand::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

struct MonitorEngine {
    sys: System,
    disks: Disks,
    networks: Networks,
    cpu_sampler: CpuTimesSampler,
    gpu_sampler: Option<GpuUsageSampler>,
    last_tick: Instant,

    nt_buf: Vec<u8>,
    prev_proc_times: HashMap<u32, (u64, u64, u64)>,
    proc_exe_cache: HashMap<u32, String>,
    known_taskmgr_pids: HashSet<u32>,
    taskmgr_seeded: bool,
    on_taskmgr_measured: Arc<dyn Fn(f64) + Send + Sync>,
    current_user: String,
    collect_gpu: bool,
    collect_per_core: bool,

    cpu_brand: String,
    cpu_usage: f32,
    cpu_freq_ghz: f32,
    physical_cores: usize,
    logical_cores: usize,
    total_memory: u64,
    used_memory: u64,
    total_disk_bps: u64,
    disk_read_bps: u64,
    disk_write_bps: u64,
    total_net_bps: u64,
    gpu_usage: f32,
    uptime_seconds: u64,
    perf_counts: PerformanceCounts,

    cpu_history: VecDeque<f32>,
    per_core_history: Vec<VecDeque<f32>>,
    mem_history: VecDeque<f32>,
    gpu_history: VecDeque<f32>,
    disk_summaries: Vec<DiskSummary>,
    net_summaries: Vec<NetworkSummary>,
    gpus: Vec<GpuInfo>,

    processes: Vec<ProcessItem>,
    services: Vec<ServiceEntry>,
    startup_items: Vec<StartupEntry>,
    app_history: HashMap<String, AppHistoryItem>,
    user_summaries: Vec<UserSummary>,
}

impl MonitorEngine {
    fn new(on_taskmgr_measured: Arc<dyn Fn(f64) + Send + Sync>) -> Result<Self, sysinfo::Error> {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_memory(MemoryRefreshKind::everything())
                .with_cpu(CpuRefreshKind::nothing().with_frequency().with_usage()),
        )?;
        sys.refresh_cpu_all();
        sys.refresh_memory();
        let disks = Disks::new_with_refreshed_list()?;
        let networks = Networks::new_with_refreshed_list()?;

        let cpu_brand = sys
            .cpus()
            .first()
            .map(|c| c.brand().trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "CPU".to_string());
        let logical_cores = sys.cpus().len().max(1);
        let physical_cores = System::physical_core_count().unwrap_or(logical_cores);
        let current_user = std::env::var("USERNAME").unwrap_or_else(|_| "USER".to_string());

        let now = Instant::now();
        let mut engine = Self {
            sys,
            disks,
            networks,
            cpu_sampler: CpuTimesSampler::new(),
            // Lazy-init PDH GPU sampler only when GPU tab/widget is active (saves ~500ms at startup!)
            gpu_sampler: None,
            last_tick: now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
            nt_buf: Vec::with_capacity(262_144),
            prev_proc_times: HashMap::with_capacity(300),
            proc_exe_cache: HashMap::with_capacity(300),
            known_taskmgr_pids: HashSet::new(),
            taskmgr_seeded: false,
            on_taskmgr_measured,
            current_user,
            collect_gpu: false,
            collect_per_core: false,
            cpu_brand,
            cpu_usage: 0.0,
            cpu_freq_ghz: 0.0,
            physical_cores,
            logical_cores,
            total_memory: 0,
            used_memory: 0,
            total_disk_bps: 0,
            disk_read_bps: 0,
            disk_write_bps: 0,
            total_net_bps: 0,
            gpu_usage: 0.0,
            uptime_seconds: 0,
            perf_counts: PerformanceCounts::default(),
            cpu_history: VecDeque::from(vec![0.0; HISTORY_LEN]),
            per_core_history: (0..logical_cores)
                .map(|_| VecDeque::from(vec![0.0; HISTORY_LEN]))
                .collect(),
            mem_history: VecDeque::from(vec![0.0; HISTORY_LEN]),
            gpu_history: VecDeque::from(vec![0.0; HISTORY_LEN]),
            disk_summaries: Vec::new(),
            net_summaries: Vec::new(),
            // Defer DXGI/Services/Startup until after the first process snapshot is emitted!
            gpus: Vec::new(),
            processes: Vec::new(),
            services: Vec::new(),
            startup_items: Vec::new(),
            app_history: HashMap::new(),
            user_summaries: Vec::new(),
        };
        engine.refresh_tick();
        Ok(engine)
    }

    fn populate_deferred_metadata(&mut self) {
        self.gpus = enumerate_gpus();
        self.services = enumerate_services();
        self.startup_items = enumerate_startup_items();
    }

    fn refresh_services_and_startup(&mut self) {
        self.services = enumerate_services();
        self.startup_items = enumerate_startup_items();
    }

    fn kill_process(&mut self, pid: u32) -> bool {
        terminate_process_by_pid(pid)
    }

    fn kill_process_tree(&mut self, root_pid: u32) -> usize {
        let mut to_kill = vec![root_pid];
        let mut idx = 0;
        while idx < to_kill.len() {
            let parent = to_kill[idx];
            for p in &self.processes {
                if p.parent_pid == Some(parent) && !to_kill.contains(&p.pid) {
                    to_kill.push(p.pid);
                }
            }
            idx += 1;
        }
        let mut killed_count = 0usize;
        for &pid in to_kill.iter().rev() {
            if self.kill_process(pid) {
                killed_count += 1;
            }
        }
        killed_count
    }

    fn refresh_tick(&mut self) {
        let dt_secs = self.last_tick.elapsed().as_secs_f64().max(0.2);
        self.last_tick = Instant::now();

        self.sys.refresh_memory();
        self.disks.refresh(false);
        self.networks.refresh(false);

        if self.collect_per_core {
            self.sys.refresh_cpu_usage();
            for (idx, cpu) in self.sys.cpus().iter().enumerate() {
                if let Some(hist) = self.per_core_history.get_mut(idx) {
                    push_history(hist, cpu.usage().clamp(0.0, 100.0));
                }
            }
        }

        let avg_mhz = if !self.sys.cpus().is_empty() {
            let sum: u64 = self.sys.cpus().iter().map(|c| c.frequency()).sum();
            sum as f32 / self.sys.cpus().len() as f32
        } else {
            0.0
        };
        if avg_mhz > 0.0 {
            self.cpu_freq_ghz = avg_mhz / 1000.0;
        }

        self.cpu_usage = self.cpu_sampler.sample_usage();
        let gpu_per_pid = if self.collect_gpu {
            let (gpu_total, per_pid) = self
                .gpu_sampler
                .get_or_insert_with(GpuUsageSampler::new)
                .sample_percent();
            self.gpu_usage = gpu_total;
            push_history(&mut self.gpu_history, self.gpu_usage);
            per_pid
        } else {
            HashMap::new()
        };

        self.total_memory = self.sys.total_memory();
        self.used_memory = self.sys.used_memory();
        self.uptime_seconds = System::uptime().unwrap_or(0);
        self.perf_counts = system_performance_counts();

        let mem_pct = if self.total_memory > 0 {
            (self.used_memory as f64 / self.total_memory as f64 * 100.0) as f32
        } else {
            0.0
        };

        push_history(&mut self.cpu_history, self.cpu_usage);
        push_history(&mut self.mem_history, mem_pct);

        // Single-syscall process snapshot via NtQuerySystemInformation
        let samples = query_all_processes_fast(&mut self.nt_buf);
        let visible_pids = visible_window_pids();
        let total_capacity_100ns = dt_secs * 10_000_000.0 * (self.logical_cores as f64);

        let mut live_pids = HashSet::with_capacity(samples.len());
        let mut total_disk_bps = 0u64;
        let mut total_read_bps = 0u64;
        let mut total_write_bps = 0u64;
        let mut procs = Vec::with_capacity(samples.len());
        let mut user_map: HashMap<String, UserSummary> = HashMap::new();
        let mut active_taskmgr_pids: HashSet<u32> = HashSet::new();

        for s in samples {
            live_pids.insert(s.pid);

            if s.name.eq_ignore_ascii_case("Taskmgr.exe") {
                active_taskmgr_pids.insert(s.pid);
                if self.taskmgr_seeded && !self.known_taskmgr_pids.contains(&s.pid) {
                    let pid = s.pid;
                    let cb = Arc::clone(&self.on_taskmgr_measured);
                    thread::spawn(move || {
                        if let Some(ms) = measure_taskmgr_startup_ms(pid) {
                            cb(ms);
                        }
                    });
                }
            }

            let exe_path = self
                .proc_exe_cache
                .entry(s.pid)
                .or_insert_with(|| query_process_exe_path(s.pid))
                .clone();

            let (cpu_percent, read_delta, write_delta) =
                if let Some(&(prev_cpu, prev_r, prev_w)) = self.prev_proc_times.get(&s.pid) {
                    let d_cpu = s.cpu_time_100ns.saturating_sub(prev_cpu) as f64;
                    let cpu_pct = if total_capacity_100ns > 0.0 {
                        ((d_cpu / total_capacity_100ns) * 100.0).clamp(0.0, 100.0) as f32
                    } else {
                        0.0
                    };
                    (
                        cpu_pct,
                        s.read_bytes.saturating_sub(prev_r),
                        s.write_bytes.saturating_sub(prev_w),
                    )
                } else {
                    (0.0, 0, 0)
                };

            self.prev_proc_times
                .insert(s.pid, (s.cpu_time_100ns, s.read_bytes, s.write_bytes));

            let read_bps = (read_delta as f64 / dt_secs).round() as u64;
            let write_bps = (write_delta as f64 / dt_secs).round() as u64;
            let disk_bps = read_bps.saturating_add(write_bps);
            total_read_bps = total_read_bps.saturating_add(read_bps);
            total_write_bps = total_write_bps.saturating_add(write_bps);
            total_disk_bps = total_disk_bps.saturating_add(disk_bps);

            let is_app = visible_pids.contains(&s.pid);
            let is_system_path = exe_path.is_empty()
                || exe_path
                    .to_ascii_lowercase()
                    .contains(r"\windows\system32\");
            let user = if is_app || !is_system_path {
                self.current_user.clone()
            } else {
                "SISTEMA".to_string()
            };

            if is_app {
                let entry = self
                    .app_history
                    .entry(s.name.clone())
                    .or_insert_with(|| AppHistoryItem {
                        name: s.name.clone(),
                        cpu_seconds: 0.0,
                        disk_bytes: 0,
                    });
                entry.cpu_seconds += (cpu_percent as f64 / 100.0) * dt_secs;
                entry.disk_bytes = entry
                    .disk_bytes
                    .saturating_add(read_delta)
                    .saturating_add(write_delta);
            }

            let u_entry = user_map
                .entry(user.clone())
                .or_insert_with(|| UserSummary {
                    user: user.clone(),
                    process_count: 0,
                    cpu_percent: 0.0,
                    memory_bytes: 0,
                    disk_bps: 0,
                });
            u_entry.process_count += 1;
            u_entry.cpu_percent += cpu_percent;
            u_entry.memory_bytes = u_entry.memory_bytes.saturating_add(s.memory_bytes);
            u_entry.disk_bps = u_entry.disk_bps.saturating_add(disk_bps);

            let gpu_percent = gpu_per_pid.get(&s.pid).copied().unwrap_or(0.0);

            procs.push(ProcessItem {
                pid: s.pid,
                parent_pid: s.parent_pid,
                name: s.name,
                exe_path,
                user,
                status: "Em execução".to_string(),
                cpu_percent,
                gpu_percent,
                memory_bytes: s.memory_bytes,
                disk_bps,
                is_app,
            });
        }

        self.prev_proc_times.retain(|pid, _| live_pids.contains(pid));
        self.proc_exe_cache.retain(|pid, _| live_pids.contains(pid));
        self.known_taskmgr_pids = active_taskmgr_pids;
        self.taskmgr_seeded = true;

        self.total_disk_bps = total_disk_bps;
        self.disk_read_bps = total_read_bps;
        self.disk_write_bps = total_write_bps;
        self.processes = procs;

        let mut users_vec: Vec<UserSummary> = user_map.into_values().collect();
        users_vec.sort_by(|a, b| a.user.to_lowercase().cmp(&b.user.to_lowercase()));
        self.user_summaries = users_vec;

        // Disks
        let disk_activity_pct = ((self.total_disk_bps as f64 / (50.0 * 1024.0 * 1024.0)) * 100.0)
            .clamp(0.0, 100.0) as f32;
        if self.disk_summaries.len() != self.disks.len() {
            self.disk_summaries = self
                .disks
                .iter()
                .enumerate()
                .map(|(idx, d)| {
                    let mount = d
                        .mount_point()
                        .to_string_lossy()
                        .trim_end_matches('\\')
                        .to_string();
                    let kind = match d.kind() {
                        sysinfo::DiskKind::SSD => "SSD",
                        sysinfo::DiskKind::HDD => "HDD",
                        _ => {
                            if d.is_removable() {
                                "Removível"
                            } else {
                                "Disco"
                            }
                        }
                    }
                    .to_string();
                    DiskSummary {
                        name: format!("Disco {idx} ({mount})"),
                        kind,
                        total_bytes: d.total_space(),
                        available_bytes: d.available_space(),
                        active_percent: if idx == 0 { disk_activity_pct } else { 0.0 },
                        history: VecDeque::from(vec![0.0; HISTORY_LEN]),
                    }
                })
                .collect();
        }
        for (idx, summary) in self.disk_summaries.iter_mut().enumerate() {
            if let Some(d) = self.disks.get(idx) {
                summary.total_bytes = d.total_space();
                summary.available_bytes = d.available_space();
            }
            let pct = if idx == 0 { disk_activity_pct } else { 0.0 };
            summary.active_percent = pct;
            push_history(&mut summary.history, pct);
        }

        // Networks
        let mut total_net_bps = 0u64;
        let mut existing_net: HashMap<String, VecDeque<f32>> = self
            .net_summaries
            .drain(..)
            .map(|n| (n.name, n.history))
            .collect();
        let mut next_nets = Vec::new();
        for (name, data) in self.networks.iter() {
            let name_str = name.to_string_lossy().into_owned();
            let rx_bps = (data.received() as f64 / dt_secs).max(0.0);
            let tx_bps = (data.transmitted() as f64 / dt_secs).max(0.0);
            total_net_bps = total_net_bps.saturating_add((rx_bps + tx_bps) as u64);

            let recv_kbps = (rx_bps * 8.0) / 1000.0;
            let send_kbps = (tx_bps * 8.0) / 1000.0;
            let mut history = existing_net
                .remove(&name_str)
                .unwrap_or_else(|| VecDeque::from(vec![0.0; HISTORY_LEN]));
            let pct = (((recv_kbps + send_kbps) / 10_000.0) * 100.0).clamp(0.0, 100.0) as f32;
            push_history(&mut history, pct);
            let ipv4 = data
                .ip_networks()
                .iter()
                .find(|ip| ip.addr.is_ipv4())
                .map(|ip| ip.addr.to_string())
                .unwrap_or_else(|| "—".to_string());

            next_nets.push(NetworkSummary {
                name: name_str,
                ipv4,
                send_kbps,
                recv_kbps,
                history,
            });
        }
        next_nets.sort_by(|a, b| a.name.cmp(&b.name));
        self.net_summaries = next_nets;
        self.total_net_bps = total_net_bps;
    }

    fn build_snapshot(&self) -> MonitorSnapshot {
        let mut app_history_list: Vec<_> = self.app_history.values().cloned().collect();
        app_history_list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

        MonitorSnapshot {
            cpu_brand: self.cpu_brand.clone(),
            cpu_usage: self.cpu_usage,
            cpu_freq_ghz: self.cpu_freq_ghz,
            physical_cores: self.physical_cores,
            logical_cores: self.logical_cores,
            total_memory: self.total_memory,
            used_memory: self.used_memory,
            disk_read_bps: self.disk_read_bps,
            disk_write_bps: self.disk_write_bps,
            total_net_bps: self.total_net_bps,
            gpu_usage: self.gpu_usage,
            uptime_seconds: self.uptime_seconds,
            perf_counts: self.perf_counts.clone(),
            cpu_history: self.cpu_history.clone(),
            per_core_history: self.per_core_history.clone(),
            mem_history: self.mem_history.clone(),
            gpu_history: self.gpu_history.clone(),
            disk_summaries: self.disk_summaries.clone(),
            net_summaries: self.net_summaries.clone(),
            gpus: self.gpus.clone(),
            processes: self.processes.clone(),
            services: self.services.clone(),
            startup_items: self.startup_items.clone(),
            app_history_list,
            user_summaries: self.user_summaries.clone(),
        }
    }
}

fn push_history(buf: &mut VecDeque<f32>, val: f32) {
    if buf.len() >= HISTORY_LEN {
        buf.pop_front();
    }
    buf.push_back(val);
}
