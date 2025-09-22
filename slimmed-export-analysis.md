# Slimmed Down Bytehound Export Analysis

## Overview

This document analyzes the requirements for creating a slimmed down version of Bytehound CLI and CLI-core that only supports the `export_fxprof_command` functionality, and explores combining `Loader::load_from_stream` and the exporter.

## Current Architecture

### export_fxprof_command Function
The current `export_fxprof_command` in `cli-core/src/lib.rs` follows this flow:

1. **Input**: Opens `.dat` file and reads debug symbols
2. **Loading**: `Loader::load_from_stream(fp, debug_symbols)` → produces `Data` struct
3. **Export**: `export_as_fxprof_with_timestamp(&data, ...)` → writes Firefox Profiler JSON

### Test Target
- `cargo test -p cli-core test_export_fxprof_command` must continue to pass
- Test uses `../samples/sample-sep15.dat` as input

## Required Files for Minimal Implementation

### Essential Core Files (Must Keep)

#### CLI Directory (`cli/`)
- `src/main.rs` - Entry point (but only ExportFxprof command)
- `Cargo.toml` - Dependencies

#### CLI-Core Directory (`cli-core/`)

**Core Functionality:**
- `src/lib.rs` - Main exports and `export_fxprof_command` function
- `src/exporter_fxprof.rs` - Firefox Profiler export logic
- `src/loader.rs` - Data loading from streams (1,860+ lines, complex)
- `src/data.rs` - All data structures (Data, Allocation, Frame, etc.)
- `src/frame.rs` - Frame definitions and methods
- `src/reader.rs` - Event parsing from input streams
- `src/threaded_lz4_stream.rs` - LZ4 decompression for input files
- `src/vecvec.rs` - DenseVecVec data structure used by allocations_by_backtrace

**External Dependencies:**
- `common/` - Event definitions and shared types
- `fast_range_map/` - RangeMap data structure

### Dependencies Analysis

**exporter_fxprof.rs dependencies:**
- std collections, io, time
- fast_bernoulli, fxprof_processed_profile, rand
- Internal: Data, Allocation, Frame, StringInterner, etc.

**loader.rs dependencies:**
- Complex: nwind (debug info), ahash, byteorder, rayon, fast_range_map
- Event parsing, address space management, debug symbol resolution
- Internal: All data structures, frame handling, etc.

**data.rs dependencies:**
- string_interner, tree structures, utility functions
- References: Frame, Tree, util functions

### Files That Can Be Removed

**Other Exporters:**
- `src/exporter_flamegraph.rs`
- `src/exporter_flamegraph_pl.rs`
- `src/exporter_heaptrack.rs`
- `src/exporter_replay.rs`

**Other Commands:**
- `src/cmd_gather.rs`
- `src/cmd_extract.rs`
- `src/cmd_analyze_size.rs`

**Additional Functionality:**
- `src/script.rs` - Scripting support
- `src/script_virtual.rs`
- `src/postprocessor.rs` - Data post-processing
- `src/squeeze.rs` - Data compression
- `src/repack.rs` - Data repacking
- `src/timeline.rs` - Timeline building

**Support Files (Check Dependencies):**
- `src/tree.rs` - May be referenced by data.rs
- `src/tree_printer.rs` - Used by data.rs for debug output
- `src/filter.rs` - Filtering functionality (may be needed)
- `src/util.rs` - Utility functions (may be needed by core files)
- `src/io_adapter.rs` - I/O adapters (may be needed)

## Combining Loader and Exporter

### Current Design Limitations

1. **Two-Phase Process**:
   - Loader builds complete `Data` structure in memory
   - Exporter processes `Data.operations()` sequentially

2. **Memory Usage**: Full data structure held in memory simultaneously

3. **Processing Order**: Loader must complete before export can begin

### Requirements for Combination

**Exporter Dependencies on Data:**
- `data.get_frame_ids(backtrace_id)` - resolve backtrace to frame IDs
- `data.get_frame(*frame_id)` - get frame details for symbols
- `data.interner().resolve(string_id)` - resolve string IDs to text
- `data.operations()` - chronologically ordered allocation events
- `data.executable()` - executable name for profile header

**Streaming Challenges:**

1. **Frame Resolution**: Frames and backtraces are resolved during loading with debug symbols
2. **String Interning**: String resolution happens during loading
3. **Event Ordering**: Operations need to be in chronological order
4. **Backtrace Dependencies**: Exporter needs immediate access to frame data when processing allocations

### Combination Strategy Options

#### Option 1: Event Streaming with Callback
- Modify loader to accept an exporter callback
- Stream allocation/deallocation events as they're processed
- Exporter maintains its own state and writes output incrementally
- **Challenge**: Exporter needs access to frame/string data as events arrive

#### Option 2: Shared State Design
- Create a shared data structure between loader and exporter
- Loader populates frames/strings as discovered
- Exporter can query this shared state during streaming
- **Challenge**: Maintains some memory overhead

#### Option 3: Two-Pass with Streaming
- First pass: Build frames/strings/backtraces (minimal memory)
- Second pass: Stream through events again, export directly
- **Challenge**: Requires reading input twice

### Recommended Approach

**Phase 1: Implement Option 1**
1. Create a trait for export callbacks during loading
2. Modify loader to call export callbacks for each allocation event
3. FxprofExporter implements the callback trait
4. Exporter maintains its own frame/string resolution by accessing loader state

**Key Changes Needed:**
- `Loader` exposes frame/string resolution methods
- `FxprofExporter` modified to work with streaming events
- Event callback mechanism in loader
- Maintain ordering guarantees

## Implementation Plan

### Phase 1: Create Slimmed Version
1. Remove unnecessary files from both `cli/` and `cli-core/`
2. Update `main.rs` to only support ExportFxprof command
3. Remove unused imports and dependencies
4. Ensure `cargo test -p cli-core test_export_fxprof_command` still passes

### Phase 2: Analyze Dependencies
1. Check which "optional" files are actually needed by core functionality
2. Minimize `util.rs`, `tree.rs` etc. to only required functions
3. Update Cargo.toml to remove unused dependencies

### Phase 3: Combine Loader and Exporter
1. Design callback trait for streaming events
2. Modify `Loader` to support streaming callbacks
3. Refactor `FxprofExporter` to work with streaming
4. Optimize memory usage

## Expected Benefits

- **Reduced Binary Size**: Remove unused exporters and commands
- **Lower Memory Usage**: Stream processing instead of full data in memory
- **Faster Processing**: Eliminate intermediate data structure building
- **Simpler Codebase**: Focus only on export functionality

## Risks and Considerations

- **Complex Refactoring**: Loader is 1,860+ lines with intricate debug symbol handling
- **State Management**: Exporter needs access to evolving loader state
- **Testing**: Must ensure output compatibility with existing Firefox Profiler format
- **Performance**: Streaming may introduce new bottlenecks in symbol resolution

## Next Steps

1. ✅ Complete this analysis
2. 🔄 Commit findings
3. Begin implementing slimmed down version
4. Test and validate reduced functionality
5. Design and implement loader/exporter combination