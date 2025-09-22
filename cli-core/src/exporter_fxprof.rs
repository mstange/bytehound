use std::collections::{HashMap, HashSet};
use std::io;
use std::io::BufWriter;
use std::time::SystemTime;

use fast_bernoulli::FastBernoulli;
use fxprof_processed_profile::debugid::DebugId;
use fxprof_processed_profile::{
    CategoryHandle, CounterHandle, FrameAddress, FrameFlags, FrameHandle, FrameSymbolInfo,
    LibraryInfo, NativeSymbolHandle, ProcessHandle, Profile, ReferenceTimestamp, SamplingInterval,
    SourceLocation, StackHandle, Symbol, ThreadHandle, Timestamp,
};
use rand::rngs::ThreadRng;

use super::{
    Allocation, AllocationId, BacktraceId, CodePointer, Data, DataPointer, Frame, Operation,
    StringId,
};
use crate::data::Deallocation;

pub struct FxprofExporter<'a> {
    profile: Profile,
    process: ProcessHandle,
    thread: ThreadHandle,
    root_stack: StackHandle,
    placeholder_dealloc_stack: StackHandle,
    backtrace_to_stack_handle: HashMap<BacktraceId, StackHandle>,
    frame_address_to_frame_handle: HashMap<(CodePointer, usize), FrameHandle>,
    lib_symbol_for_module_string: HashMap<Option<StringId>, NativeSymbolHandle>,

    memory_counter: CounterHandle,
    alloc_count_since_last_counter_sample: u32,
    next_counter_sample_timestamp: u64,
    total_memory_at_last_counter_sample: u64,
    cur_total_memory: u64,

    bernoulli_filter: Option<(FastBernoulli, ThreadRng, HashSet<DataPointer>)>,

    data: &'a Data,
}

/*
    Format of the heaptrack data file:
      Header:
        v <heaptrack_version> <file_format_version>
        X <cmdline>
        I <page_size> <total_memory_in_pages>
      Allocation:
        + <alloc_info_index>
      Deallocation:
        - <alloc_info_index>
      Alloc info:
        a <size> <trace_index>
      Timestamp:
        c <ms_since_initial>
      Trace:
        t <frame_handle> <parent_stack_handle>
      IP:
        i <address> <module_name_index> [<function_name_index>] [<file_name_index> <line>] [for each inlined frame: <function_name_index> <file_name_index> <line>]...
      String:
        s <string>
*/

impl<'a> FxprofExporter<'a> {
    fn new(data: &'a Data, probability_per_byte: Option<f64>, reference_timestamp: Option<SystemTime>) -> Self {
        let reference_time = reference_timestamp.unwrap_or_else(SystemTime::now);
        let mut profile = Profile::new(
            data.executable(),
            ReferenceTimestamp::from_system_time(reference_time),
            SamplingInterval::from_millis(1),
        );
        let process = profile.add_process(
            data.executable(),
            0,
            Timestamp::from_millis_since_reference(0.0),
        );
        let thread = profile.add_thread(
            process,
            0,
            Timestamp::from_millis_since_reference(0.0),
            true,
        );

        let root_label = profile.handle_for_string("(root)");
        let root_frame = profile.handle_for_frame_with_label(
            thread,
            root_label,
            CategoryHandle::OTHER,
            FrameFlags::empty(),
        );
        let root_stack = profile.handle_for_stack(thread, root_frame, None);

        let placeholder_label = profile.handle_for_string("(placeholder samples)");
        let placeholder_frame = profile.handle_for_frame_with_label(
            thread,
            placeholder_label,
            CategoryHandle::OTHER,
            FrameFlags::empty(),
        );
        let placeholder_stack = profile.handle_for_stack(thread, placeholder_frame, None);
        let mut deep_placeholder_stack = placeholder_stack;
        for _ in 0..200 {
            deep_placeholder_stack =
                profile.handle_for_stack(thread, placeholder_frame, Some(deep_placeholder_stack));
        }

        let dealloc_label = profile.handle_for_string("(dealloc)");
        let dealloc_frame = profile.handle_for_frame_with_label(
            thread,
            dealloc_label,
            CategoryHandle::OTHER,
            FrameFlags::empty(),
        );
        let dealloc_stack = profile.handle_for_stack(thread, dealloc_frame, None);

        let memory_counter =
            profile.add_counter(process, "malloc", "Memory", "Amount of allocated memory");

        let bernoulli_filter = match probability_per_byte {
            Some(_p) => {
                let mut rng = rand::thread_rng();
                let bernoulli = FastBernoulli::new(0.000005, &mut rng);
                let included_allocs = HashSet::new();
                Some((bernoulli, rng, included_allocs))
            }
            None => None,
        };

        Self {
            profile,
            process,
            thread,
            placeholder_dealloc_stack: dealloc_stack,
            root_stack,
            backtrace_to_stack_handle: HashMap::new(),
            frame_address_to_frame_handle: HashMap::new(),
            lib_symbol_for_module_string: HashMap::new(),

            memory_counter,
            alloc_count_since_last_counter_sample: 0,
            next_counter_sample_timestamp: 0,
            total_memory_at_last_counter_sample: 0,
            cur_total_memory: 0,

            bernoulli_filter,

            data,
        }
    }

    fn get_size(&self, allocation: &Allocation) -> u64 {
        allocation.size + allocation.extra_usable_space as u64
    }

    fn emit_memory_counter_sample(&mut self, timestamp_us: u64) {
        let delta = self.cur_total_memory.wrapping_sub(self.total_memory_at_last_counter_sample) as i64;
        self.profile.add_counter_sample(
            self.memory_counter,
            Timestamp::from_nanos_since_reference(timestamp_us * 1000),
            delta as f64,
            self.alloc_count_since_last_counter_sample,
        );
        self.total_memory_at_last_counter_sample = self.cur_total_memory;
        self.alloc_count_since_last_counter_sample = 0;
    }

    pub fn update_total_memory(&mut self, timestamp: crate::Timestamp, total_memory: u64) {
        const COUNTER_SAMPLING_INTERVAL_US: u64 = 1000; // 1 ms

        if self.next_counter_sample_timestamp < timestamp.as_usecs() {
            self.emit_memory_counter_sample(self.next_counter_sample_timestamp);
            let last_sample_time_stamp_before_next = (timestamp.as_usecs()
                / COUNTER_SAMPLING_INTERVAL_US)
                * COUNTER_SAMPLING_INTERVAL_US;
            if last_sample_time_stamp_before_next > self.next_counter_sample_timestamp
                && last_sample_time_stamp_before_next < timestamp.as_usecs()
            {
                self.emit_memory_counter_sample(last_sample_time_stamp_before_next);
            }
            self.next_counter_sample_timestamp =
                last_sample_time_stamp_before_next + COUNTER_SAMPLING_INTERVAL_US;
        }

        self.alloc_count_since_last_counter_sample += 1;
        self.cur_total_memory = total_memory;
    }

    pub fn handle_alloc(&mut self, allocation: &Allocation) {
        if let Some((bernoulli, rng, included_allocs)) = &mut self.bernoulli_filter {
            let include_this_allocation = bernoulli.multi_trial(allocation.size as u32, rng);
            if include_this_allocation {
                included_allocs.insert(allocation.pointer);
            } else {
                return;
            }
        }

        let size = self.get_size(allocation);
        let backtrace = self.resolve_stack_handle(allocation.backtrace);
        self.profile.add_allocation_sample(
            self.process,
            Timestamp::from_nanos_since_reference(allocation.timestamp.as_usecs() * 1000),
            Some(backtrace),
            allocation.pointer,
            size as i64,
        );
    }

    pub fn handle_dealloc(&mut self, allocation: &Allocation, deallocation: &Deallocation) {
        if let Some((_bernoulli, _rng, included_allocs)) = &mut self.bernoulli_filter {
            if !included_allocs.remove(&allocation.pointer) {
                return;
            }
        }

        let size = self.get_size(allocation);
        let backtrace = match deallocation.backtrace {
            Some(backtrace) => self.resolve_stack_handle(backtrace),
            None => self.placeholder_dealloc_stack,
        };
        self.profile.add_allocation_sample(
            self.process,
            Timestamp::from_nanos_since_reference(deallocation.timestamp.as_usecs() * 1000),
            Some(backtrace),
            allocation.pointer,
            -(size as i64),
        );
    }

    fn resolve_stack_handle(&mut self, backtrace_id: BacktraceId) -> StackHandle {
        if let Some(&stack_handle) = self.backtrace_to_stack_handle.get(&backtrace_id) {
            return stack_handle;
        }

        let mut parent_stack_handle = self.root_stack;
        let frame_ids = self.data.get_frame_ids(backtrace_id);
        if frame_ids.is_empty() {
            warn!("Empty backtrace with ID = {:?}", backtrace_id);
            return parent_stack_handle;
        }

        let mut inline_depth = 0;
        for frame_id in frame_ids.iter().rev() {
            let frame = self.data.get_frame(*frame_id);
            if frame.is_inline() {
                inline_depth += 1;
            } else {
                inline_depth = 0;
            }
            let frame_handle = self.resolve_frame_handle(frame, inline_depth);
            parent_stack_handle =
                self.profile
                    .handle_for_stack(self.thread, frame_handle, Some(parent_stack_handle));
        }

        self.backtrace_to_stack_handle
            .insert(backtrace_id, parent_stack_handle);
        parent_stack_handle
    }

    fn resolve_frame_handle(&mut self, frame: &Frame, inline_depth: usize) -> FrameHandle {
        let address = frame.address();
        if let Some(&handle) = self
            .frame_address_to_frame_handle
            .get(&(address, inline_depth))
        {
            return handle;
        }

        let native_symbol = self.resolve_library_symbol(frame.library());

        // Use raw addresses only - no symbol resolution
        // Firefox Profiler will handle symbolication with proper library info
        let frame_symbol_info = FrameSymbolInfo {
            name: None,  // No function name resolution
            native_symbol,
            source_location: SourceLocation {
                file_path: None,  // No source file resolution
                line: None,       // No line number resolution
                col: None,
            },
        };
        let frame = self.profile.handle_for_frame_with_address_and_symbol(
            self.thread,
            FrameAddress::InstructionPointer(address.raw()),
            frame_symbol_info,
            inline_depth as u16,
            CategoryHandle::OTHER,
            FrameFlags::empty(),
        );

        self.frame_address_to_frame_handle
            .insert((address, inline_depth), frame);

        frame
    }

    fn resolve_library_symbol(
        &mut self,
        library_name_string_id: Option<StringId>,
    ) -> NativeSymbolHandle {
        *self
            .lib_symbol_for_module_string
            .entry(library_name_string_id)
            .or_insert_with(|| {
                let name_str = match library_name_string_id {
                    Some(string_id) => self.data.interner().resolve(string_id).unwrap(),
                    None => "<unknown>",
                };

                // Try to find real library information from loader data
                let (debug_id, code_id, arch, debug_path) = if let Some(binary_data) = self.data.binaries.get(name_str) {
                    // Found real binary data - extract accurate information
                    let debug_id = binary_data.build_id()
                        .and_then(|build_id| {
                            // Convert build_id bytes to hex string and parse as DebugId
                            let hex_string = build_id.iter().map(|b| format!("{:02x}", b)).collect::<String>();
                            hex_string.parse().ok()
                        })
                        .unwrap_or_else(DebugId::nil);

                    let code_id = binary_data.build_id().map(|id| {
                        id.iter().map(|b| format!("{:02x}", b)).collect::<String>()
                    });

                    // Get architecture from the binary data if available
                    let arch = Some(self.data.architecture.clone());

                    // Use the binary name as debug path
                    let debug_path = name_str.to_string();

                    (debug_id, code_id, arch, debug_path)
                } else {
                    // Fallback to placeholder values
                    (DebugId::nil(), None, None, name_str.to_string())
                };

                let lib = self.profile.add_lib(LibraryInfo {
                    name: name_str.to_string(),
                    debug_name: name_str.to_string(),
                    path: name_str.to_string(),
                    debug_path,
                    debug_id,
                    code_id,
                    arch,
                });
                let sym = Symbol {
                    address: 0,
                    size: None,
                    name: String::from("<symbol>"),
                };
                self.profile
                    .handle_for_native_symbol(self.thread, lib, &sym)
            })
    }


    fn finish(&mut self) {
        self.emit_memory_counter_sample(self.next_counter_sample_timestamp);
    }

    fn write_profile(&self, writer: impl io::Write) -> Result<(), io::Error> {
        let writer = BufWriter::new(writer);
        serde_json::to_writer(writer, &self.profile)?;
        Ok(())
    }
}

pub fn export_as_fxprof<T: io::Write, F: FnMut(AllocationId, &Allocation) -> bool>(
    data: &Data,
    probability_per_byte: Option<f64>,
    data_out: T,
    filter: F,
) -> io::Result<()> {
    export_as_fxprof_with_timestamp(data, probability_per_byte, data_out, filter, None)
}

pub fn export_as_fxprof_with_timestamp<T: io::Write, F: FnMut(AllocationId, &Allocation) -> bool>(
    data: &Data,
    probability_per_byte: Option<f64>,
    data_out: T,
    mut filter: F,
    reference_timestamp: Option<SystemTime>,
) -> io::Result<()> {
    let mut exporter = FxprofExporter::new(data, probability_per_byte, reference_timestamp);
    let mut total_memory = 0;
    for op in data.operations() {
        match op {
            Operation::Allocation {
                allocation,
                allocation_id,
                ..
            } => {
                total_memory += allocation.size;
                exporter.update_total_memory(allocation.timestamp, total_memory);

                if !filter(allocation_id, allocation) {
                    continue;
                }

                exporter.handle_alloc(allocation);
            }
            Operation::Deallocation {
                allocation,
                deallocation,
                allocation_id,
                ..
            } => {
                total_memory -= allocation.size;
                exporter.update_total_memory(deallocation.timestamp, total_memory);

                if !filter(allocation_id, allocation) {
                    continue;
                }

                exporter.handle_dealloc(allocation, deallocation);
            }
            Operation::Reallocation {
                old_allocation,
                deallocation,
                new_allocation,
                allocation_id,
                ..
            } => {
                total_memory -= old_allocation.size;
                exporter.update_total_memory(deallocation.timestamp, total_memory);
                total_memory += new_allocation.size;
                exporter.update_total_memory(new_allocation.timestamp, total_memory);

                if filter(allocation_id, old_allocation) {
                    exporter.handle_dealloc(old_allocation, deallocation);
                }

                if filter(allocation_id, new_allocation) {
                    exporter.handle_alloc(new_allocation);
                }
            }
        }
    }

    exporter.finish();
    let _ = exporter.write_profile(data_out);

    Ok(())
}
