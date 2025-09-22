# Slimmed Export - Firefox Profiler Only

## Current Status

The codebase has been reduced to Firefox Profiler export only. The loader has been streamlined but still builds a full `Data` structure in memory.

## What's been done

- Removed unused commands and exporters
- Firefox Profiler export uses raw addresses with accurate library information
- Streamlined loader's `finalize()` method (removed sorting, statistics, chain analysis)
- Removed unused fields from `Data` structure and associated methods

## Still has unused code

Compiler warnings show:
- `AllocationChain` struct never constructed
- `GroupStatistics` struct (only used by loader internally)
- `DenseVecVec` never constructed (was for `allocations_by_backtrace`)
- Various helper methods (`binary_search_range`, `sorted_by`, etc.)
- Symbol resolution code in loader (we use raw addresses now)

## Next Steps

### More cleanup possible

The exporter only needs from Data:
- `executable()`, `architecture`
- `get_frame_ids()`, `get_frame()`
- `interner().resolve()`
- `operations()` iterator
- Direct field access: `binaries`, `address_space_maps`

The loader still does unnecessary work:
- Still tracks `group_stats` internally (events collected but never used)
- Still does full symbol resolution with `address_to_frame()` even though we output raw addresses
- Complex address space reloading logic

### Consider removing

- `vecvec.rs` file entirely (DenseVecVec unused)
- `tree.rs` and `tree_printer.rs` (likely unused)
- AllocationChain and GroupStatistics types
- More methods from data.rs that aren't called by exporter

### Possible future simplification

Instead of building a complete `Data` structure:
1. Loader could stream events directly to exporter
2. Keep only lookup tables in memory (frames, backtraces, strings)
3. Process allocations as they arrive (after sorting chronologically)

But current approach works fine - 1 second processing for 108MB output.