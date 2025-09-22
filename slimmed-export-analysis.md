# Slimmed Export - Firefox Profiler Only

## Current Status

The codebase has been successfully slimmed to Firefox Profiler export only. Significant unused code has been removed, and the loader has been streamlined to focus only on required functionality.

## What's been done

- Removed unused commands and exporters
- Firefox Profiler export uses raw addresses with accurate library information
- Streamlined loader's `finalize()` method (removed sorting, statistics, chain analysis)
- Removed unused fields from `Data` structure and associated methods
- **Completed cleanup of unused code:**
  - Removed `AllocationChain` struct and methods
  - Removed `GroupStatistics` struct and tracking
  - Removed `vecvec.rs` file entirely (DenseVecVec never used)
  - Removed unused helper methods (`binary_search_range`, `sorted_by`, etc.)
  - Removed unnecessary symbol resolution code in loader
  - Cleaned up unused imports and test code

## Firefox Profiler exporter requirements

Analysis shows the exporter only needs these Data methods:
- `executable()`, `architecture` (metadata)
- `get_frame_ids()`, `get_frame()` (frame lookup)
- `interner().resolve()` (string resolution)
- `operations()` iterator (allocation/deallocation events)
- Direct field access: `binaries`, `address_space_maps` (library info)

## Remaining cleanup opportunities

- Tree-related methods in `data.rs` are unused by Firefox Profiler export:
  - `raw_tree()`, `tree_by_source()`, `dump_tree()`
  - `get_dynamic_constants()`, `get_dynamic_statics()`
  - Could potentially remove `tree.rs` and `tree_printer.rs` modules

## Future optimization possibilities

For even more aggressive optimization:
1. Loader could stream events directly to exporter
2. Keep only lookup tables in memory (frames, backtraces, strings)
3. Process allocations as they arrive (after sorting chronologically)

But current approach works well - processes sample files in ~1 second.