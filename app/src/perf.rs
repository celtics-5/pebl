//! On-demand CPU / GPU / RAM snapshots for the system-performance popover.
//!
//! One worker, blocked on a channel while details are closed. The UI sends only visibility changes;
//! visible details receive a snapshot about once a second. Missing counters remain unavailable.
//! The PDH query opens lazily and is released after a minute with details closed.
//!
//! Sources: CPU is `\Processor Information(_Total)\% Processor Utility` (what Task Manager shows; can exceed
//! 100 with turbo, so capped). GPU is `\GPU Engine(*)\Utilization Percentage`, summed per adapter and engine
//! across processes, then the busiest engine (Task Manager's "GPU" figure), capped at 100. RAM is
//! (total - available) / total physical memory from GlobalMemoryStatusEx. Details: CPU speed (% Processor Performance x
//! Processor Frequency), counts and commit from GetPerformanceInfo, GPU memory from `GPU Adapter Memory(*)`.

/// One system snapshot; missing counters stay unavailable instead of displaying invented zeroes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
    pub load: [Option<f64>; 3],
    pub memory: Option<(u64, u64)>,
    pub uptime_secs: u64,
    pub ghz: Option<f64>,
    /// Processes, threads, handles.
    pub counts: Option<(u32, u32, u32)>,
    /// Commit (used, limit) and the system cache, bytes.
    pub commit: Option<(u64, u64)>,
    pub cached: u64,
    /// GPU memory in use: dedicated, shared (bytes, all adapters).
    pub gpu_memory: Option<(u64, u64)>,
}

static GPU: std::sync::OnceLock<Option<(String, u64)>> = std::sync::OnceLock::new();

/// The main graphics adapter (most dedicated memory): name and dedicated bytes, once the sampler has looked.
pub fn gpu_adapter() -> Option<&'static (String, u64)> {
    GPU.get()?.as_ref()
}

/// `sink` receives a snapshot about once a second while the performance details are visible.
#[cfg(target_os = "windows")]
pub use win::set_active as set_active_with;

#[cfg(not(target_os = "windows"))]
pub fn set_active_with(_open: bool, _make_sink: impl FnOnce() -> Box<dyn Fn(Sample) + Send>) {}


#[cfg(target_os = "windows")]
mod win {
    use super::Sample;
    use std::{
        collections::{HashMap, HashSet},
        hash::{DefaultHasher, Hash, Hasher},
        sync::{
            OnceLock,
            mpsc::{self, Receiver, RecvTimeoutError, Sender},
        },
        time::Duration,
    };
    use windows::{
        Win32::System::{
            Performance::{
                PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE, PDH_FMT, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
                PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
                PdhGetFormattedCounterArrayW, PdhGetFormattedCounterValue, PdhOpenQueryW,
            },
            ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION},
            SystemInformation::{GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX},
        },
        core::{PCWSTR, w},
    };

    /// pdh.h PDH_FMT_NOCAP100 (not exported by the windows crate): % Processor Utility goes over 100 with turbo.
    const PDH_FMT_NOCAP100: PDH_FMT = PDH_FMT(0x8000);
    /// The first reading after opening covers this long (rate counters need two collections).
    const FIRST: Duration = Duration::from_millis(250);
    const EVERY: Duration = Duration::from_secs(1);
    /// Closed this long: the PDH query is released.
    const RELEASE: Duration = Duration::from_secs(60);

    static CONTROL: OnceLock<Sender<bool>> = OnceLock::new();

    pub fn set_active(open: bool, make_sink: impl FnOnce() -> Box<dyn Fn(Sample) + Send>) {
        let control = CONTROL.get_or_init(|| {
            let (sender, receiver) = mpsc::channel();
            let sink = make_sink();
            std::thread::spawn(move || run(sink, receiver));
            sender
        });
        let _ = control.send(open);
    }

    fn run(sink: Box<dyn Fn(Sample) + Send>, control: Receiver<bool>) {
        let (mut active, mut primed) = (false, false);
        let mut sampler: Option<Sampler> = None;
        loop {
            let message = if active {
                control.recv_timeout(if primed { EVERY } else { FIRST })
            } else if sampler.is_some() {
                control.recv_timeout(RELEASE)
            } else {
                control.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match message {
                Ok(mut open) => {
                    while let Ok(next) = control.try_recv() {
                        open = next;
                    }
                    if open && !active {
                        // Start the measuring interval now, so the first reading arrives quickly and is fresh.
                        let sampler = sampler.get_or_insert_with(Sampler::new);
                        sampler.seen.clear();
                        sampler.collect();
                        primed = false;
                    }
                    active = open;
                }
                Err(RecvTimeoutError::Timeout) if active => {
                    primed = true;
                    if let Some(sampler) = sampler.as_mut() {
                        sink(sampler.sample());
                    }
                }
                Err(RecvTimeoutError::Timeout) => sampler = None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    struct Sampler {
        query: PDH_HQUERY,
        cpu: Option<PDH_HCOUNTER>,
        gpu: Option<PDH_HCOUNTER>,
        performance: Option<PDH_HCOUNTER>,
        frequency: Option<PDH_HCOUNTER>,
        dedicated: Option<PDH_HCOUNTER>,
        shared: Option<PDH_HCOUNTER>,
        /// Reused between samples; the GPU wildcard expands to hundreds of engine instances.
        items: Vec<u8>,
        /// Hashes of the GPU engine instances in the last sample, and a spare set to build the next in.
        seen: HashSet<u64>,
        next: HashSet<u64>,
    }

    impl Sampler {
        fn new() -> Self {
            super::GPU.get_or_init(adapter);
            let mut query = PDH_HQUERY::default();
            unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
            let add = |path: PCWSTR| {
                let mut counter = PDH_HCOUNTER::default();
                (unsafe { PdhAddEnglishCounterW(query, path, 0, &mut counter) } == 0).then_some(counter)
            };
            Self {
                query,
                cpu: add(w!("\\Processor Information(_Total)\\% Processor Utility")),
                gpu: add(w!("\\GPU Engine(*)\\Utilization Percentage")),
                performance: add(w!("\\Processor Information(_Total)\\% Processor Performance")),
                frequency: add(w!("\\Processor Information(_Total)\\Processor Frequency")),
                dedicated: add(w!("\\GPU Adapter Memory(*)\\Dedicated Usage")),
                shared: add(w!("\\GPU Adapter Memory(*)\\Shared Usage")),
                items: Vec::new(),
                seen: HashSet::new(),
                next: HashSet::new(),
            }
        }

        fn collect(&mut self) {
            unsafe { PdhCollectQueryData(self.query) };
        }

        fn sample(&mut self) -> Sample {
            self.collect();
            let (memory, info) = (memory(), performance_info());
            Sample {
                load: [self.cpu(), self.gpu(), memory.map(|(used, total)| used as f64 * 100.0 / total as f64)],
                memory,
                uptime_secs: unsafe { GetTickCount64() } / 1000,
                ghz: value(self.performance).zip(value(self.frequency)).map(|(p, mhz)| p * mhz / 100_000.0),
                counts: info.map(|i| (i.ProcessCount, i.ThreadCount, i.HandleCount)),
                commit: info.map(|i| ((i.CommitTotal * i.PageSize) as u64, (i.CommitLimit * i.PageSize) as u64)),
                cached: info.map_or(0, |i| (i.SystemCache * i.PageSize) as u64),
                gpu_memory: self.sum(self.dedicated).zip(self.sum(self.shared)),
            }
        }

        fn cpu(&self) -> Option<f64> {
            value(self.cpu).map(|v| v.clamp(0.0, 100.0))
        }

        /// One counter's total over all its instances (bytes, for GPU memory).
        fn sum(&mut self, counter: Option<PDH_HCOUNTER>) -> Option<u64> {
            let items = array(&mut self.items, counter?)?;
            Some(items.iter().filter(|i| valid(0, i.FmtValue.CStatus)).map(|i| unsafe { i.FmtValue.Anonymous.doubleValue }).sum::<f64>() as u64)
        }

        fn gpu(&mut self) -> Option<f64> {
            let items = array(&mut self.items, self.gpu?)?;
            // Instance names look like pid_123_luid_0x0_0xABC_phys_0_eng_0_engtype_3D.
            // Keys borrow the UTF-16 names straight from the buffer: no string copies for hundreds of instances a second.
            let luid_tag = b"luid_".map(u16::from);
            // One total per engine, not per engine type: cards have several of a type, and adding those up overstated it.
            let mut engines: HashMap<&[u16], f64> = HashMap::with_capacity(32);
            for item in items {
                if !valid(0, item.FmtValue.CStatus) {
                    continue;
                }
                let name = unsafe { item.szName.as_wide() };
                let mut hasher = DefaultHasher::new();
                name.hash(&mut hasher);
                let id = hasher.finish();
                self.next.insert(id);
                // An instance's first reading (a player just starting to draw) can be wildly high: it counts from its second.
                if !self.seen.is_empty() && !self.seen.contains(&id) {
                    continue;
                }
                // Everything after the process id: adapter, physical card, engine number and type.
                let Some(luid) = name.windows(luid_tag.len()).position(|window| window == luid_tag) else { continue };
                *engines.entry(&name[luid..]).or_default() += unsafe { item.FmtValue.Anonymous.doubleValue };
            }
            std::mem::swap(&mut self.seen, &mut self.next);
            self.next.clear();
            Some(engines.values().fold(0.0_f64, |busiest, &load| busiest.max(load)).clamp(0.0, 100.0))
        }
    }

    impl Drop for Sampler {
        fn drop(&mut self) {
            unsafe { PdhCloseQuery(self.query) };
        }
    }

    /// A wildcard counter's instances, read into `buf` (reused; the GPU wildcard expands to hundreds).
    fn array(buf: &mut Vec<u8>, counter: PDH_HCOUNTER) -> Option<&[PDH_FMT_COUNTERVALUE_ITEM_W]> {
        let (mut size, mut count) = (buf.len() as u32, 0u32);
        // Two-call pattern: ask for the size, then fill (retry once if instances appeared in between).
        for _ in 0..2 {
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    counter,
                    PDH_FMT_DOUBLE,
                    &mut size,
                    &mut count,
                    (!buf.is_empty()).then(|| buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W),
                )
            };
            if status == 0 && !buf.is_empty() {
                break;
            }
            if size as usize <= buf.len() {
                return None;
            }
            buf.resize(size as usize, 0);
            size = buf.len() as u32;
        }
        if buf.is_empty() {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W, count as usize) })
    }

    fn value(counter: Option<PDH_HCOUNTER>) -> Option<f64> {
        let mut value = PDH_FMT_COUNTERVALUE::default();
        let status = unsafe { PdhGetFormattedCounterValue(counter?, PDH_FMT(PDH_FMT_DOUBLE.0 | PDH_FMT_NOCAP100.0), None, &mut value) };
        valid(status, value.CStatus).then(|| unsafe { value.Anonymous.doubleValue })
    }

    fn performance_info() -> Option<PERFORMANCE_INFORMATION> {
        let mut info = PERFORMANCE_INFORMATION { cb: size_of::<PERFORMANCE_INFORMATION>() as u32, ..Default::default() };
        unsafe { GetPerformanceInfo(&mut info, info.cb) }.ok().map(|_| info)
    }

    /// The hardware adapter with the most dedicated memory.
    fn adapter() -> Option<(String, u64)> {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        let mut best: Option<(String, u64)> = None;
        for i in 0.. {
            let Ok(desc) = (unsafe { factory.EnumAdapters1(i).and_then(|a| a.GetDesc1()) }) else { break };
            let memory = desc.DedicatedVideoMemory as u64;
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 && best.as_ref().is_none_or(|b| memory > b.1) {
                let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                best = Some((String::from_utf16_lossy(&desc.Description[..len]), memory));
            }
        }
        best
    }

    fn valid(status: u32, counter_status: u32) -> bool {
        status == 0 && (counter_status == PDH_CSTATUS_VALID_DATA || counter_status == PDH_CSTATUS_NEW_DATA)
    }

    fn memory() -> Option<(u64, u64)> {
        let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        unsafe { GlobalMemoryStatusEx(&mut memory) }.ok()?;
        (memory.ullTotalPhys > 0).then(|| (memory.ullTotalPhys - memory.ullAvailPhys, memory.ullTotalPhys))
    }
}
