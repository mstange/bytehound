use std::collections::{HashMap, HashSet};
use std::io;
use std::io::BufWriter;
use std::time::SystemTime;

use fast_bernoulli::FastBernoulli;
use fxprof_processed_profile::debugid::DebugId;
use fxprof_processed_profile::{
    CategoryHandle, CounterHandle, FrameAddress, FrameFlags, FrameHandle, LibraryHandle,
    LibraryInfo, ProcessHandle, Profile, ReferenceTimestamp, SamplingInterval, StackHandle,
    ThreadHandle, Timestamp,
};
use nwind::{BinaryData, DebugInfoIndex};
use rand::rngs::ThreadRng;
use uuid::Uuid;

use super::{
    Allocation, AllocationId, BacktraceId, CodePointer, Data, DataPointer, Frame, Operation,
};
use crate::data::Deallocation;

pub struct FxprofExporter<'a> {
    profile: Profile,
    process: ProcessHandle,
    thread: ThreadHandle,
    root_stack: StackHandle,
    placeholder_dealloc_stack: StackHandle,
    backtrace_to_stack_handle: HashMap<BacktraceId, StackHandle>,
    frame_address_to_frame_handle: HashMap<CodePointer, FrameHandle>,

    memory_counter: CounterHandle,
    alloc_count_since_last_counter_sample: u32,
    next_counter_sample_timestamp: u64,
    total_memory_at_last_counter_sample: u64,
    cur_total_memory: u64,

    bernoulli_filter: Option<(FastBernoulli, ThreadRng, HashSet<DataPointer>)>,

    data: &'a Data,
    debug_info_index: Option<DebugInfoIndex>,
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
    fn new_with_debug_symbols(
        data: &'a Data,
        probability_per_byte: Option<f64>,
        reference_timestamp: Option<SystemTime>,
        debug_symbols: Option<Vec<std::path::PathBuf>>,
    ) -> Self {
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

        // Create debug info index if debug symbols are provided
        let debug_info_index = if let Some(debug_symbols) = debug_symbols {
            let mut debug_info_index = DebugInfoIndex::new();
            for path in debug_symbols {
                debug_info_index.add(path.as_ref() as &std::path::Path);
            }
            Some(debug_info_index)
        } else {
            None
        };

        let mut exporter = Self {
            profile,
            process,
            thread,
            placeholder_dealloc_stack: dealloc_stack,
            root_stack,
            backtrace_to_stack_handle: HashMap::new(),
            frame_address_to_frame_handle: HashMap::new(),

            memory_counter,
            alloc_count_since_last_counter_sample: 0,
            next_counter_sample_timestamp: 0,
            total_memory_at_last_counter_sample: 0,
            cur_total_memory: 0,

            bernoulli_filter,

            data,
            debug_info_index,
        };

        // NEW: Process all libraries immediately during initialization
        exporter.initialize_all_libraries();
        exporter
    }

    fn initialize_all_libraries(&mut self) {
        // Iterate through all known binaries and create library entries
        for (library_path, binary_data) in &self.data.binaries {
            let lib_handle = self.create_library_from_binary_data(library_path, binary_data);
            self.add_all_mappings_for_library(library_path, lib_handle);
        }
    }

    fn create_library_from_binary_data(
        &mut self,
        library_path: &str,
        binary_data: &BinaryData,
    ) -> LibraryHandle {
        let name_str = get_basename(library_path);

        let debug_id = binary_data
            .build_id()
            .map(|build_id| DebugId::from_identifier(build_id, true))
            .unwrap_or_else(DebugId::nil);

        let code_id = binary_data
            .build_id()
            .map(|id| id.iter().map(|b| format!("{:02x}", b)).collect::<String>());

        // Resolve actual debug file path if debug info index is available
        let debug_path = if let Some(debug_info_index) = &mut self.debug_info_index {
            // Try to find a local debug file using the same logic as the original loader
            let debug_binary_data =
                debug_info_index.get(name_str, binary_data.debuglink(), binary_data.build_id());
            if let Some(debug_binary_data) = debug_binary_data {
                // Use the path from the debug binary data if found, but make it absolute
                let local_path = debug_binary_data.name();
                std::fs::canonicalize(local_path)
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| local_path.to_string())
            } else {
                // Fall back to original path if no debug file found
                library_path.to_string()
            }
        } else {
            // No debug info index available, use original path
            library_path.to_string()
        };

        self.profile.add_lib(LibraryInfo {
            name: name_str.to_string(),
            debug_name: name_str.to_string(),
            path: library_path.to_string(),
            debug_path,
            debug_id,
            code_id,
            arch: Some(self.data.architecture.clone()),
        })
    }

    fn add_all_mappings_for_library(&mut self, library_path: &str, lib_handle: LibraryHandle) {
        // Find all memory mappings for this library
        for region in self.data.address_space_maps.values() {
            if region.name == library_path {
                // Get the address range for this region
                let start_addr = region.start;
                let end_addr = region.end;

                // Add mapping: start_avma, end_avma, relative_address_at_start
                // For now, assume relative_address_at_start is 0 (maps to beginning of library)
                self.profile.add_lib_mapping(
                    self.process,
                    lib_handle,
                    start_addr,
                    end_addr,
                    0, // relative_address_at_start - assuming maps to library start
                );
            }
        }
    }

    fn get_size(&self, allocation: &Allocation) -> u64 {
        allocation.size + allocation.extra_usable_space as u64
    }

    fn emit_memory_counter_sample(&mut self, timestamp_us: u64) {
        let delta = self
            .cur_total_memory
            .wrapping_sub(self.total_memory_at_last_counter_sample) as i64;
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

        for frame_id in frame_ids.iter().rev() {
            let frame = self.data.get_frame(*frame_id);
            let frame_handle = self.resolve_frame_handle(frame);
            parent_stack_handle =
                self.profile
                    .handle_for_stack(self.thread, frame_handle, Some(parent_stack_handle));
        }

        self.backtrace_to_stack_handle
            .insert(backtrace_id, parent_stack_handle);
        parent_stack_handle
    }

    fn resolve_frame_handle(&mut self, frame: &Frame) -> FrameHandle {
        let address = frame.address();
        if let Some(&handle) = self.frame_address_to_frame_handle.get(&address) {
            return handle;
        }

        // No more per-frame library resolution - libraries are initialized upfront
        let frame_handle = self.profile.handle_for_frame_with_address(
            self.thread,
            FrameAddress::InstructionPointer(address.raw()),
            CategoryHandle::OTHER,
            FrameFlags::empty(),
        );

        self.frame_address_to_frame_handle
            .insert(address, frame_handle);

        frame_handle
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

pub fn export_as_fxprof_with_timestamp<
    T: io::Write,
    F: FnMut(AllocationId, &Allocation) -> bool,
>(
    data: &Data,
    probability_per_byte: Option<f64>,
    data_out: T,
    filter: F,
    reference_timestamp: Option<SystemTime>,
) -> io::Result<()> {
    export_as_fxprof_with_timestamp_and_debug_symbols_impl(
        data,
        probability_per_byte,
        data_out,
        filter,
        reference_timestamp,
        None,
    )
}

pub fn export_as_fxprof_with_timestamp_and_debug_symbols<
    T: io::Write,
    F: FnMut(AllocationId, &Allocation) -> bool,
>(
    data: &Data,
    probability_per_byte: Option<f64>,
    data_out: T,
    filter: F,
    reference_timestamp: Option<SystemTime>,
    debug_symbols: Vec<std::path::PathBuf>,
) -> io::Result<()> {
    export_as_fxprof_with_timestamp_and_debug_symbols_impl(
        data,
        probability_per_byte,
        data_out,
        filter,
        reference_timestamp,
        Some(debug_symbols),
    )
}

fn export_as_fxprof_with_timestamp_and_debug_symbols_impl<
    T: io::Write,
    F: FnMut(AllocationId, &Allocation) -> bool,
>(
    data: &Data,
    probability_per_byte: Option<f64>,
    data_out: T,
    mut filter: F,
    reference_timestamp: Option<SystemTime>,
    debug_symbols: Option<Vec<std::path::PathBuf>>,
) -> io::Result<()> {
    let mut exporter = FxprofExporter::new_with_debug_symbols(
        data,
        probability_per_byte,
        reference_timestamp,
        debug_symbols,
    );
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

pub trait DebugIdExt {
    /// Creates a DebugId from some identifier. The identifier could be
    /// an ELF build ID, or a hash derived from the text section.
    /// The `little_endian` argument specifies whether the object file
    /// is targeting a little endian architecture.
    fn from_identifier(identifier: &[u8], little_endian: bool) -> Self;

    /// Creates a DebugId from a hash of the first 4096 bytes of the .text section.
    /// The `little_endian` argument specifies whether the object file
    /// is targeting a little endian architecture.
    #[allow(unused)]
    fn from_text_first_page(text_first_page: &[u8], little_endian: bool) -> Self;
}

impl DebugIdExt for DebugId {
    fn from_identifier(identifier: &[u8], little_endian: bool) -> Self {
        // Make sure that we have exactly 16 bytes available, either truncate or fill
        // the remainder with zeros.
        // ELF build IDs are usually 20 bytes, so if the identifier is an ELF build ID
        // then we're performing a lossy truncation.
        let mut d = [0u8; 16];
        let shared_len = identifier.len().min(d.len());
        d[0..shared_len].copy_from_slice(&identifier[0..shared_len]);

        // Pretend that the build ID was stored as a UUID with u32 u16 u16 fields inside
        // the file. Parse those fields in the endianness of the file. Then use
        // Uuid::from_fields to serialize them as big endian.
        // For ELF build IDs this is a bit silly, because ELF build IDs aren't actually
        // field-based UUIDs, but this is what the tools in the breakpad and
        // sentry/symbolic universe do, so we do the same for compatibility with those
        // tools.
        let (d1, d2, d3) = if little_endian {
            (
                u32::from_le_bytes([d[0], d[1], d[2], d[3]]),
                u16::from_le_bytes([d[4], d[5]]),
                u16::from_le_bytes([d[6], d[7]]),
            )
        } else {
            (
                u32::from_be_bytes([d[0], d[1], d[2], d[3]]),
                u16::from_be_bytes([d[4], d[5]]),
                u16::from_be_bytes([d[6], d[7]]),
            )
        };
        let uuid = Uuid::from_fields(d1, d2, d3, d[8..16].try_into().unwrap());
        DebugId::from_uuid(uuid)
    }

    // This algorithm XORs 16-byte chunks directly into a 16-byte buffer.
    fn from_text_first_page(text_first_page: &[u8], little_endian: bool) -> Self {
        const UUID_SIZE: usize = 16;
        const PAGE_SIZE: usize = 4096;
        let mut hash = [0; UUID_SIZE];
        for (i, byte) in text_first_page.iter().cloned().take(PAGE_SIZE).enumerate() {
            hash[i % UUID_SIZE] ^= byte;
        }
        DebugId::from_identifier(&hash, little_endian)
    }
}

fn get_basename(path: &str) -> &str {
    if path.is_empty() {
        return path;
    }

    let path = if path.as_bytes().last().cloned().unwrap() == b'/' {
        &path[0..path.len() - 1]
    } else {
        path
    };

    &path[path.rfind("/").map(|index| index + 1).unwrap_or(0)..]
}
