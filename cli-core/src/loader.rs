use std::borrow::Cow;
// Removed RefCell import - not needed for slimmed export
use std::cmp;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::mem;
use std::ops::{Deref, Range};
use std::sync::Arc;
use std::time::Instant;

use ahash::AHashMap as HashMap;
use ahash::AHashSet as HashSet;
use nwind::proc_maps::parse as parse_maps;
use nwind::proc_maps::Region;
use nwind::{arch, AddressSpace, BinaryData, DebugInfoIndex, IAddressSpace};
use rayon::prelude::*;
use std::collections::hash_map;

use common::event::{self, AllocBody, Event, FramesInvalidated, HeaderBody};
use fast_range_map::RangeMap;

use crate::data::{
    Allocation, AllocationFlags, AllocationId, BacktraceId, BacktraceStorageRef, CodePointer, Data,
    DataPointer, Deallocation, FrameId, GroupStatistics, Mallopt, OperationId, ThreadId, Timestamp,
};
use crate::reader::parse_events;

#[derive(Clone, PartialEq, Eq, Default, Debug, Hash)]
#[allow(dead_code)]
pub struct AddressMapping {
    pub declared_address: u64,
    pub actual_address: u64,
    pub file_offset: u64,
    pub size: u64,
}

pub struct Loader {
    // NOTE: Removed id and interner for slimmed export - not used in Firefox Profiler output
    header: HeaderBody,
    address_space: Box<dyn IAddressSpace>,
    address_space_needs_reloading: bool,
    debug_info_index: DebugInfoIndex,
    binaries: HashMap<String, Arc<BinaryData>>,
    pending_address_space_maps: Vec<Region>,
    address_space_maps: RangeMap<Region>,
    backtraces: Vec<BacktraceStorageRef>,
    backtraces_storage: Vec<FrameId>,
    backtrace_to_id: HashMap<Vec<u64>, BacktraceId>,
    backtrace_remappings: HashMap<u64, BacktraceId>,
    group_stats: Vec<GroupStatistics>,
    operations: Vec<(Timestamp, OperationId)>,
    allocations: Vec<Allocation>,
    allocation_map: HashMap<(u64, u64), AllocationId>,
    allocation_range_map_dirty: bool,
    allocations_by_backtrace: HashMap<BacktraceId, Vec<AllocationId>>,
    frames: Vec<CodePointer>,
    frame_to_id: HashMap<CodePointer, FrameId>,
    frames_by_address: HashMap<u64, Range<usize>>,
    shared_ptr_backtraces: HashSet<BacktraceId>,
    shared_ptr_allocations: HashMap<DataPointer, AllocationId>,
    total_allocated: u64,
    total_allocated_count: u64,
    total_freed: u64,
    total_freed_count: u64,
    frame_skip_ranges: Vec<Range<u64>>,
    symbol_new_range: Range<u64>,
    marker: u32,
    timestamp_to_wall_clock: u64,
    maximum_backtrace_depth: u32,
    previous_backtrace_on_thread: HashMap<u32, Vec<u64>>,
    // NOTE: Removed string_id_map for slimmed export - not used in Firefox Profiler output
    last_timestamp: Timestamp,
    mallopts: Vec<Mallopt>,
    // NOTE: Map infrastructure removed for slimmed export - not used in Firefox Profiler output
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

fn into_key(id: event::AllocationId, pointer: DataPointer) -> (u64, u64) {
    if !id.is_invalid() && !id.is_untracked() {
        (id.thread, id.allocation)
    } else {
        (0, pointer)
    }
}

impl Loader {
    pub fn new(header: HeaderBody, debug_info_index: DebugInfoIndex) -> Self {
        let address_space: Box<dyn IAddressSpace> = match &*header.arch {
            "arm" => Box::new(AddressSpace::<arch::arm::Arch>::new()),
            "x86_64" => Box::new(AddressSpace::<arch::amd64::Arch>::new()),
            "mips64" => Box::new(AddressSpace::<arch::mips64::Arch>::new()),
            "aarch64" => Box::new(AddressSpace::<arch::aarch64::Arch>::new()),
            _ => panic!("Unknown architecture: {}", header.arch),
        };

        let _flags = header.flags;
        let timestamp = header.timestamp;
        let wall_clock_secs = header.wall_clock_secs;
        let wall_clock_nsecs = header.wall_clock_nsecs;

        let mut loader = Loader {
            // NOTE: Removed id and interner for slimmed export
            header,
            address_space,
            address_space_needs_reloading: true,
            debug_info_index,
            binaries: Default::default(),
            pending_address_space_maps: Default::default(),
            address_space_maps: RangeMap::new(),
            backtraces: Default::default(),
            backtraces_storage: Default::default(),
            backtrace_to_id: Default::default(),
            backtrace_remappings: Default::default(),
            group_stats: Default::default(),
            operations: Vec::with_capacity(100000),
            allocations: Vec::with_capacity(100000),
            allocation_map: Default::default(),
            allocation_range_map_dirty: true,
            allocations_by_backtrace: Default::default(),
            frames: Default::default(),
            frame_to_id: Default::default(),
            frames_by_address: Default::default(),
            shared_ptr_backtraces: Default::default(),
            shared_ptr_allocations: Default::default(),
            total_allocated: 0,
            total_allocated_count: 0,
            total_freed: 0,
            total_freed_count: 0,
            frame_skip_ranges: Vec::with_capacity(4),
            symbol_new_range: -1_i64 as u64..0,
            marker: 0,
            timestamp_to_wall_clock: 0,
            maximum_backtrace_depth: 0,
            previous_backtrace_on_thread: Default::default(),
            // NOTE: Removed string_id_map initialization for slimmed export
            last_timestamp: Timestamp::min(),
            mallopts: Default::default(),
        };

        loader.update_timestamp_to_wall_clock(timestamp, wall_clock_secs, wall_clock_nsecs);
        loader
    }

    fn update_timestamp_to_wall_clock(
        &mut self,
        timestamp: Timestamp,
        wall_clock_secs: u64,
        wall_clock_nsecs: u64,
    ) {
        self.timestamp_to_wall_clock = Timestamp::from_timespec(wall_clock_secs, wall_clock_nsecs)
            .as_usecs()
            .wrapping_sub(timestamp.as_usecs());
    }

    pub fn load_from_stream<
        F: Read + Send + 'static,
        D: AsRef<OsStr>,
        I: IntoIterator<Item = D>,
    >(
        fp: F,
        debug_symbols: I,
    ) -> Result<Data, io::Error> {
        debug!("Starting to load data...");

        let start_timestamp = Instant::now();
        let (header, event_stream) = parse_events(fp)?;

        let mut debug_info_index = DebugInfoIndex::new();
        for path in debug_symbols {
            debug_info_index.add(path.as_ref());
        }

        let mut loader = Loader::new(header, debug_info_index);

        for event in event_stream {
            let event = event?;
            loader.process(event);
        }

        let output = loader.finalize();
        let elapsed = start_timestamp.elapsed();
        info!(
            "Loaded data in {}s {:03}",
            elapsed.as_secs(),
            elapsed.subsec_millis()
        );
        Ok(output)
    }

    fn shift_timestamp(&self, timestamp: Timestamp) -> Timestamp {
        Timestamp::from_usecs(
            timestamp
                .as_usecs()
                .wrapping_add(self.timestamp_to_wall_clock),
        )
    }

    fn parse_flags(&self, backtrace: BacktraceId, flags: u32) -> AllocationFlags {
        let mut allocation_flags = AllocationFlags::empty();
        if self.shared_ptr_backtraces.contains(&backtrace) {
            allocation_flags |= AllocationFlags::IS_SHARED_PTR;
        }

        if flags & event::ALLOC_FLAG_PREV_IN_USE != 0 {
            allocation_flags |= AllocationFlags::IS_PREV_IN_USE;
        }

        if flags & event::ALLOC_FLAG_MMAPED != 0 {
            allocation_flags |= AllocationFlags::IS_MMAPED;
        }

        if flags & event::ALLOC_FLAG_NON_MAIN_ARENA != 0 {
            allocation_flags |= AllocationFlags::IN_NON_MAIN_ARENA;
        }

        if flags & event::ALLOC_FLAG_CALLOC != 0 {
            allocation_flags |= AllocationFlags::IS_CALLOC;
        }

        if flags & event::ALLOC_FLAG_JEMALLOC != 0 {
            allocation_flags |= AllocationFlags::IS_JEMALLOC;
        }

        if self.shared_ptr_backtraces.contains(&backtrace) {
            allocation_flags |= AllocationFlags::IS_SHARED_PTR;
        }

        allocation_flags
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_alloc(
        &mut self,
        id: event::AllocationId,
        timestamp: Timestamp,
        pointer: DataPointer,
        size: u64,
        backtrace: BacktraceId,
        thread: ThreadId,
        flags: u32,
        extra_usable_space: u32,
    ) {
        self.last_timestamp = std::cmp::max(self.last_timestamp, timestamp);

        let flags = self.parse_flags(backtrace, flags);
        let allocation_id = AllocationId::new(self.allocations.len() as _);
        let allocation = Allocation {
            pointer,
            timestamp,
            size,
            thread,
            backtrace,
            deallocation: None,
            reallocation: None,
            reallocated_from: None,
            first_allocation_in_chain: None,
            position_in_chain: 0,
            flags,
            extra_usable_space,
            marker: self.marker,
        };

        let key = into_key(id, pointer);
        let entry = self.allocation_map.entry(key);
        if let hash_map::Entry::Occupied(entry) = entry {
            warn!(
                "Duplicate allocation of 0x{:016X}; old backtrace = {:?}, new backtrace = {:?}",
                pointer,
                self.allocations[entry.get().raw() as usize].backtrace,
                backtrace
            );
            return;
        }

        let group_stats = &mut self.group_stats[allocation.backtrace.raw() as usize];
        group_stats.first_allocation = cmp::min(group_stats.first_allocation, timestamp);
        group_stats.last_allocation = cmp::max(group_stats.last_allocation, timestamp);
        group_stats.min_size = cmp::min(group_stats.min_size, allocation.usable_size());
        group_stats.max_size = cmp::max(group_stats.max_size, allocation.usable_size());
        group_stats.alloc_count += 1;
        group_stats.alloc_size += allocation.usable_size();

        self.allocations.push(allocation);
        entry.or_insert(allocation_id);
        self.total_allocated += size;
        self.total_allocated_count += 1;

        let op = OperationId::new_allocation(allocation_id);
        self.operations.push((timestamp, op));

        if flags.contains(AllocationFlags::IS_SHARED_PTR) {
            self.shared_ptr_allocations.insert(pointer, allocation_id);
        }

        self.allocation_range_map_dirty = true;
        self.allocations_by_backtrace
            .get_mut(&backtrace)
            .unwrap()
            .push(allocation_id);
    }

    fn handle_free(
        &mut self,
        id: event::AllocationId,
        timestamp: Timestamp,
        pointer: DataPointer,
        backtrace: Option<BacktraceId>,
        thread: ThreadId,
    ) {
        self.last_timestamp = std::cmp::max(self.last_timestamp, timestamp);

        let key = into_key(id, pointer);
        let allocation_id = match self.allocation_map.remove(&key) {
            Some(id) => id,
            None => {
                debug!(
                    "Unknown deallocation of 0x{:016X} at backtrace = {:?}",
                    pointer, backtrace
                );
                return;
            }
        };

        let allocation = &mut self.allocations[allocation_id.raw() as usize];
        allocation.deallocation = Some(Deallocation {
            timestamp,
            thread,
            backtrace,
        });
        self.total_freed += allocation.size;
        self.total_freed_count += 1;
        let group_stats = &mut self.group_stats[allocation.backtrace.raw() as usize];
        group_stats.free_count += 1;
        group_stats.free_size += allocation.usable_size();

        let op = OperationId::new_deallocation(allocation_id);
        self.operations.push((timestamp, op));

        if allocation.is_shared_ptr() {
            self.shared_ptr_allocations.remove(&allocation.pointer);
        }

        self.allocation_range_map_dirty = true;
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_realloc(
        &mut self,
        id: event::AllocationId,
        timestamp: Timestamp,
        old_pointer: DataPointer,
        new_pointer: DataPointer,
        size: u64,
        backtrace: BacktraceId,
        thread: ThreadId,
        flags: u32,
        extra_usable_space: u32,
    ) {
        self.last_timestamp = std::cmp::max(self.last_timestamp, timestamp);

        let old_key = into_key(id, old_pointer);
        let allocation_id = match self.allocation_map.remove(&old_key) {
            Some(id) => id,
            None => return,
        };

        let flags = self.parse_flags(backtrace, flags);
        let reallocation_id = AllocationId::new(self.allocations.len() as _);
        {
            let allocation = &mut self.allocations[allocation_id.raw() as usize];
            assert!(!allocation.is_shared_ptr());

            allocation.deallocation = Some(Deallocation {
                timestamp,
                thread,
                backtrace: Some(backtrace),
            });
            allocation.reallocation = Some(reallocation_id);
            self.total_freed += allocation.size;
            self.total_freed_count += 1;
            self.group_stats[allocation.backtrace.raw() as usize].free_count += 1;
            self.group_stats[allocation.backtrace.raw() as usize].free_size +=
                allocation.usable_size();
        }

        let reallocation = Allocation {
            pointer: new_pointer,
            timestamp,
            size,
            thread,
            backtrace,
            deallocation: None,
            reallocation: None,
            reallocated_from: Some(allocation_id),
            first_allocation_in_chain: None,
            position_in_chain: 0,
            flags,
            extra_usable_space,
            marker: self.marker,
        };

        let new_key = into_key(id, new_pointer);
        let entry = self.allocation_map.entry(new_key);
        if let hash_map::Entry::Occupied(entry) = entry {
            warn!( "Duplicate allocation (during realloc) of 0x{:016X}; old backtrace = {:?}, new backtrace = {:?}", new_pointer, self.allocations[ entry.get().raw() as usize ].backtrace, backtrace );
            return;
        }

        let group_stats = &mut self.group_stats[reallocation.backtrace.raw() as usize];
        group_stats.first_allocation = cmp::min(group_stats.first_allocation, timestamp);
        group_stats.last_allocation = cmp::max(group_stats.last_allocation, timestamp);
        group_stats.min_size = cmp::min(group_stats.min_size, reallocation.usable_size());
        group_stats.max_size = cmp::max(group_stats.max_size, reallocation.usable_size());
        group_stats.alloc_count += 1;
        group_stats.alloc_size += reallocation.usable_size();

        self.allocations.push(reallocation);
        entry.or_insert(reallocation_id);
        self.total_allocated += size;
        self.total_allocated_count += 1;

        let op = OperationId::new_reallocation(reallocation_id);
        self.operations.push((timestamp, op));

        self.allocation_range_map_dirty = true;
        self.allocations_by_backtrace
            .get_mut(&backtrace)
            .unwrap()
            .push(reallocation_id);
    }

    pub(crate) fn lookup_backtrace(&mut self, backtrace: u64) -> Option<BacktraceId> {
        let backtrace_id = self.backtrace_remappings.get(&backtrace).cloned()?;
        self.allocations_by_backtrace
            .entry(backtrace_id)
            .or_default();
        Some(backtrace_id)
    }

    fn reload_address_space(&mut self) {
        if !self.address_space_needs_reloading {
            return;
        }

        self.address_space_needs_reloading = false;

        let mut maps = Vec::new();

        self.frame_skip_ranges.clear();
        for region in std::mem::take(&mut self.pending_address_space_maps) {
            if region.name.contains("libmemory_profiler") || region.name.contains("libbytehound") {
                if self
                    .frame_skip_ranges
                    .last()
                    .map(|last_range| last_range.end == region.start)
                    .unwrap_or(false)
                {
                    let last_range = self.frame_skip_ranges.last_mut().unwrap();
                    last_range.end = region.end;
                } else {
                    self.frame_skip_ranges.push(region.start..region.end);
                }
            }

            maps.push((region.start..region.end, region));
        }

        for range in &self.frame_skip_ranges {
            debug!("Skip range: 0x{:016X}-0x{:016X}", range.start, range.end);
        }

        self.address_space_maps = RangeMap::from_vec(maps);
        let binaries: Vec<_> = self.binaries.values().cloned().collect();
        for binary_data in binaries {
            self.scan_for_symbols(&binary_data);
        }

        let binaries = &self.binaries;
        let debug_info_index = &mut self.debug_info_index;
        let regions: Vec<Region> = self.address_space_maps.values().cloned().collect();
        self.address_space.reload(regions, &mut |region, handle| {
            handle.should_load_frame_descriptions(false);

            let basename = get_basename(&region.name);
            let debug_binary_data = if let Some(binary_data) = binaries.get(&region.name).cloned() {
                let debug_binary_data =
                    debug_info_index.get(basename, binary_data.debuglink(), binary_data.build_id());
                handle.set_binary(binary_data);
                debug_binary_data
            } else {
                debug_info_index.get(basename, None, None)
            };

            if let Some(debug_binary_data) = debug_binary_data {
                handle.set_debug_binary(debug_binary_data.clone());
            }
        });
    }

    fn scan_for_symbols(&mut self, _binary_data: &BinaryData) {
        // NOTE: Disabled for slimmed export - Map infrastructure removed
        return;

        // Removed symbol scanning code - not needed for slimmed export
    }

    fn handle_backtrace(&mut self, id: BacktraceId, potentially_call_to_new: bool) {
        let (_offset, length) = self.backtraces[id.raw() as usize];
        self.maximum_backtrace_depth = cmp::max(self.maximum_backtrace_depth, length as _);

        // Shared pointer detection removed - not needed for Firefox Profiler export
        let _ = potentially_call_to_new;

        self.allocations_by_backtrace.entry(id).or_default();

        assert_eq!(self.group_stats.len(), id.raw() as usize);
        self.group_stats.push(Default::default());
    }

    fn add_backtrace<F>(
        &mut self,
        raw_id: u64,
        addresses: Cow<[u64]>,
        mut callback: F,
    ) -> Option<BacktraceId>
    where
        F: FnMut(FrameId, bool),
    {
        self.reload_address_space();

        let mut is_call_to_new = false;
        let mut to_skip = addresses
            .iter()
            .take_while(|&&address| {
                let address = address - 1;
                for range in &self.frame_skip_ranges {
                    if address >= range.start && address <= range.end {
                        return true;
                    }
                }

                if address >= self.symbol_new_range.start && address < self.symbol_new_range.end {
                    is_call_to_new = true;
                    return true;
                }

                false
            })
            .count();

        to_skip = to_skip.saturating_sub(1);

        if let Some(target_id) = self.backtrace_to_id.get(&addresses[to_skip..]).cloned() {
            self.backtrace_remappings.insert(raw_id, target_id);
            return None;
        }

        let mut addresses = addresses.into_owned();
        addresses.drain(0..to_skip);

        let backtrace_storage_offset = self.backtraces_storage.len();
        let backtrace_storage = &mut self.backtraces_storage;
        let frames = &mut self.frames;
        let frame_to_id = &mut self.frame_to_id;

        for (index, &address) in addresses.iter().enumerate() {
            let is_bytehound_tail = index == 0
                && self
                    .frame_skip_ranges
                    .iter()
                    .any(|range| address >= range.start && address <= range.end);
            let address = if address > 0 { address - 1 } else { 0 };
            if let Some(range) = self.frames_by_address.get(&address).cloned() {
                for index in range {
                    let frame_id = backtrace_storage[index];
                    backtrace_storage.push(frame_id);
                    callback(frame_id, false);
                }
            } else {
                let offset = backtrace_storage.len();
                // For Firefox Profiler export, we only need raw addresses - no symbolication
                let frame = CodePointer::new(address);
                let (frame_id, is_new) = if let Some(&frame_id) = frame_to_id.get(&frame) {
                    (frame_id, false)
                } else {
                    let frame_id = frames.len();
                    frame_to_id.insert(frame, frame_id);
                    frames.push(frame);
                    (frame_id, true)
                };

                callback(frame_id, is_new);
                backtrace_storage.push(frame_id);

                if is_bytehound_tail && backtrace_storage.len() > offset {
                    backtrace_storage.drain(offset..backtrace_storage.len() - 1);
                }

                self.frames_by_address
                    .insert(address, offset..backtrace_storage.len());
            }
        }

        let id = BacktraceId::new(self.backtraces.len() as _);
        self.backtrace_remappings.insert(raw_id, id);

        let backtrace_length = backtrace_storage.len() - backtrace_storage_offset;
        let backtrace_storage_ref = (backtrace_storage_offset as _, backtrace_length as _);

        self.backtrace_to_id.insert(addresses, id);
        self.backtraces.push(backtrace_storage_ref);

        self.handle_backtrace(id, is_call_to_new);
        Some(id)
    }

    pub(crate) fn expand_partial_backtrace(
        previous_backtrace_on_thread: &mut HashMap<u32, Vec<u64>>,
        thread: u32,
        frames_invalidated: FramesInvalidated,
        partial_addresses: impl ExactSizeIterator<Item = u64>,
    ) -> Vec<u64> {
        match frames_invalidated {
            FramesInvalidated::All => {
                let mut addresses = Vec::new();
                mem::swap(
                    previous_backtrace_on_thread.entry(thread).or_default(),
                    &mut addresses,
                );

                addresses.clear();
                addresses.extend(partial_addresses);
                addresses
            }
            FramesInvalidated::Some(frames_invalidated) => {
                let old_addresses = previous_backtrace_on_thread.entry(thread).or_default();
                let new_iter = partial_addresses;
                let old_iter = old_addresses
                    .iter()
                    .cloned()
                    .skip(frames_invalidated as usize);
                new_iter.chain(old_iter).collect()
            }
        }
    }

    pub(crate) fn process_backtrace_event<F>(
        &mut self,
        event: Event,
        callback: F,
    ) -> Option<BacktraceId>
    where
        F: FnMut(FrameId, bool),
    {
        match event {
            Event::PartialBacktrace {
                id: raw_id,
                thread,
                frames_invalidated,
                addresses: partial_addresses,
            } => {
                let addresses = Self::expand_partial_backtrace(
                    &mut self.previous_backtrace_on_thread,
                    thread,
                    frames_invalidated,
                    partial_addresses.iter().cloned(),
                );
                let backtrace_id =
                    self.add_backtrace(raw_id, addresses.as_slice().into(), callback);
                *self.previous_backtrace_on_thread.get_mut(&thread).unwrap() = addresses;

                backtrace_id
            }
            Event::PartialBacktrace32 {
                id: raw_id,
                thread,
                frames_invalidated,
                addresses: partial_addresses,
            } => {
                let addresses = Self::expand_partial_backtrace(
                    &mut self.previous_backtrace_on_thread,
                    thread,
                    frames_invalidated,
                    partial_addresses.iter().cloned().map(|value| value as u64),
                );
                let backtrace_id =
                    self.add_backtrace(raw_id, addresses.as_slice().into(), callback);
                *self.previous_backtrace_on_thread.get_mut(&thread).unwrap() = addresses;

                backtrace_id
            }
            Event::Backtrace {
                id: raw_id,
                addresses,
            } => self.add_backtrace(raw_id, addresses, callback),
            Event::Backtrace32 {
                id: raw_id,
                addresses,
            } => self.add_backtrace(
                raw_id,
                addresses.iter().map(|&p| p as u64).collect(),
                callback,
            ),
            _ => {
                unreachable!();
            }
        }
    }

    pub fn process(&mut self, event: Event) {
        match event {
            Event::Header(header) => {
                assert_eq!(header.id, self.header.id);
                assert_eq!(header.initial_timestamp, self.header.initial_timestamp);
            }
            Event::File {
                ref path,
                ref contents,
                ..
            }
            | Event::File64 {
                ref path,
                ref contents,
                ..
            } if path == "/proc/self/maps" => {
                let contents = String::from_utf8_lossy(contents);
                trace!("/proc/self/maps:\n{}", contents);

                self.pending_address_space_maps = parse_maps(&contents);
                self.address_space_needs_reloading = true;
            }
            Event::MemoryMapEx {
                map_id: _,
                address: _,
                requested_length: _,
                mmap_protection: _,
                mmap_flags: _,
                source,
                requested_address: _,
                file_descriptor: _,
                offset: _,
            } => {
                // NOTE: Disabled for slimmed export - not used in Firefox Profiler output
                let timestamp = self.shift_timestamp(source.timestamp);
                self.last_timestamp = std::cmp::max(self.last_timestamp, timestamp);
            }
            Event::AddRegion {
                timestamp,
                map_id: _,
                address: _,
                length: _,
                file_offset: _,
                inode: _,
                major: _,
                minor: _,
                flags: _,
                name: _,
            } => {
                // NOTE: Disabled for slimmed export - not used in Firefox Profiler output
                let timestamp = self.shift_timestamp(timestamp);
                self.last_timestamp = std::cmp::max(self.last_timestamp, timestamp);
            }
            Event::RemoveRegion {
                timestamp,
                map_id: _,
                address: _,
                length: _,
                sources: _,
            } => {
                // NOTE: Disabled for slimmed export - not used in Firefox Profiler output
                let timestamp = self.shift_timestamp(timestamp);
                self.last_timestamp = std::cmp::max(self.last_timestamp, timestamp);
            }
            Event::UpdateRegionUsage {
                timestamp,
                map_id: _,
                address: _,
                length: _,
                anonymous: _,
                shared_clean: _,
                shared_dirty: _,
                private_clean: _,
                private_dirty: _,
                swap: _,
            } => {
                // NOTE: Disabled for slimmed export - not used in Firefox Profiler output
                let timestamp = self.shift_timestamp(timestamp);
                self.last_timestamp = std::cmp::max(self.last_timestamp, timestamp);
            }
            Event::File {
                ref path,
                ref contents,
                ..
            }
            | Event::File64 {
                ref path,
                ref contents,
                ..
            } => {
                if !contents.starts_with(b"\x7FELF") {
                    return;
                }

                trace!("File: {}", path);
                if let Ok(binary_data) =
                    BinaryData::load_from_owned_bytes(path, contents.clone().into_owned())
                {
                    self.scan_for_symbols(&binary_data);
                    self.binaries
                        .insert(path.deref().to_owned(), Arc::new(binary_data));
                }
            }
            event @ Event::PartialBacktrace { .. }
            | event @ Event::PartialBacktrace32 { .. }
            | event @ Event::Backtrace { .. }
            | event @ Event::Backtrace32 { .. } => {
                self.process_backtrace_event(event, |_, _| {});
            }
            Event::String { id: _, string: _ } => {
                // NOTE: Disabled for slimmed export - string interning not used in Firefox Profiler output
            }
            Event::DecodedFrame { address, .. } => {
                // For Firefox Profiler export, we only need the raw address
                let frame = CodePointer::new(address);
                self.frames.push(frame);
            }
            Event::DecodedBacktrace { frames } => {
                let id = BacktraceId::new(self.backtraces.len() as _);
                self.backtrace_remappings.insert(id.raw() as _, id);

                let backtrace_storage_offset = self.backtraces_storage.len();
                self.backtraces_storage
                    .extend(frames.iter().cloned().map(|id| id as usize));
                let backtrace_length = self.backtraces_storage.len() - backtrace_storage_offset;
                let backtrace_storage_ref = (backtrace_storage_offset as _, backtrace_length as _);
                self.backtraces.push(backtrace_storage_ref);
                self.handle_backtrace(id, true);
            }
            Event::Alloc {
                timestamp,
                allocation:
                    AllocBody {
                        pointer,
                        size,
                        backtrace,
                        thread,
                        flags,
                        extra_usable_space,
                        preceding_free_space: _,
                    },
            } => {
                let timestamp = self.shift_timestamp(timestamp);
                let backtrace = self.lookup_backtrace(backtrace).unwrap();
                self.handle_alloc(
                    event::AllocationId::UNTRACKED,
                    timestamp,
                    pointer,
                    size,
                    backtrace,
                    thread,
                    flags,
                    extra_usable_space,
                );
            }
            Event::AllocEx {
                id,
                timestamp,
                allocation:
                    AllocBody {
                        pointer,
                        size,
                        backtrace,
                        thread,
                        flags,
                        extra_usable_space,
                        preceding_free_space: _,
                    },
            } => {
                let timestamp = self.shift_timestamp(timestamp);
                let backtrace = self.lookup_backtrace(backtrace).unwrap();
                self.handle_alloc(
                    id,
                    timestamp,
                    pointer,
                    size,
                    backtrace,
                    thread,
                    flags,
                    extra_usable_space,
                );
            }
            Event::Realloc {
                timestamp,
                old_pointer,
                allocation:
                    AllocBody {
                        pointer,
                        size,
                        backtrace,
                        thread,
                        flags,
                        extra_usable_space,
                        preceding_free_space: _,
                    },
            } => {
                let timestamp = self.shift_timestamp(timestamp);
                let backtrace = self.lookup_backtrace(backtrace).unwrap();
                self.handle_realloc(
                    event::AllocationId::UNTRACKED,
                    timestamp,
                    old_pointer,
                    pointer,
                    size,
                    backtrace,
                    thread,
                    flags,
                    extra_usable_space,
                );
            }
            Event::ReallocEx {
                id,
                timestamp,
                old_pointer,
                allocation:
                    AllocBody {
                        pointer,
                        size,
                        backtrace,
                        thread,
                        flags,
                        extra_usable_space,
                        preceding_free_space: _,
                    },
            } => {
                let timestamp = self.shift_timestamp(timestamp);
                let backtrace = self.lookup_backtrace(backtrace).unwrap();
                self.handle_realloc(
                    id,
                    timestamp,
                    old_pointer,
                    pointer,
                    size,
                    backtrace,
                    thread,
                    flags,
                    extra_usable_space,
                );
            }
            Event::Free {
                timestamp,
                pointer,
                backtrace,
                thread,
            } => {
                let timestamp = self.shift_timestamp(timestamp);
                let backtrace = self.lookup_backtrace(backtrace);
                self.handle_free(
                    event::AllocationId::UNTRACKED,
                    timestamp,
                    pointer,
                    backtrace,
                    thread,
                );
            }
            Event::FreeEx {
                id,
                timestamp,
                pointer,
                backtrace,
                thread,
            } => {
                let timestamp = self.shift_timestamp(timestamp);
                let backtrace = self.lookup_backtrace(backtrace);
                self.handle_free(id, timestamp, pointer, backtrace, thread);
            }
            Event::MemoryMap { .. } => {
                // Deprecated - no longer used
            }
            Event::MemoryUnmap { .. } => {
                // Deprecated - no longer used
            }
            Event::Mallopt {
                timestamp,
                backtrace,
                thread,
                param,
                value,
                result,
            } => {
                let timestamp = self.shift_timestamp(timestamp);
                let backtrace = self.lookup_backtrace(backtrace).unwrap();
                let kind = param.into();
                let mallopt = Mallopt {
                    timestamp,
                    backtrace,
                    thread,
                    kind,
                    value,
                    result,
                };
                self.mallopts.push(mallopt);
            }
            Event::Environ { .. } => {
                // TODO
            }
            Event::WallClock {
                timestamp,
                sec,
                nsec,
            } => {
                self.update_timestamp_to_wall_clock(timestamp, sec, nsec);
            }
            Event::Marker { value } => {
                self.marker = value;
            }
            Event::MemoryDump { .. } => {
                // Memory scanning for shared pointers - disabled and not needed for export_as_fxprof
            }
            Event::GroupStatistics {
                backtrace,
                first_allocation,
                last_allocation,
                free_count,
                free_size,
                min_size,
                max_size,
            } => {
                let first_allocation = self.shift_timestamp(first_allocation);
                let last_allocation = self.shift_timestamp(last_allocation);
                let backtrace = self.lookup_backtrace(backtrace).unwrap();
                let group_stats = &mut self.group_stats[backtrace.raw() as usize];
                group_stats.first_allocation =
                    cmp::min(group_stats.first_allocation, first_allocation);
                group_stats.last_allocation =
                    cmp::max(group_stats.last_allocation, last_allocation);
                group_stats.min_size = cmp::min(group_stats.min_size, min_size);
                group_stats.max_size = cmp::max(group_stats.max_size, max_size);
                group_stats.alloc_count += free_count;
                group_stats.alloc_size += free_size;
                group_stats.free_count += free_count;
                group_stats.free_size += free_size;
            }
        }
    }

    pub fn finalize(mut self) -> Data {
        // Sort operations chronologically - this is the only sorting we need for Firefox Profiler
        self.operations.par_sort_by_key(|(timestamp, _)| *timestamp);
        let operations: Vec<_> = self.operations.into_iter().map(|(_, op)| op).collect();

        // Shrink essential collections to fit
        self.allocations.shrink_to_fit();
        self.frames.shrink_to_fit();
        self.backtraces.shrink_to_fit();
        self.backtraces_storage.shrink_to_fit();

        Data {
            // NOTE: Removed unused fields for slimmed export
            executable: String::from_utf8_lossy(&self.header.executable).into_owned(),
            architecture: self.header.arch,
            pointer_size: self.header.pointer_size as _,
            operations,
            allocations: self.allocations,
            frames: self.frames,
            backtraces: self.backtraces,
            backtraces_storage: self.backtraces_storage,
            // Library information for accurate Firefox Profiler export
            binaries: self.binaries,
            address_space_maps: self.address_space_maps,
        }
    }
}
