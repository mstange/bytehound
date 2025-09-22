# Plan: Library Information Without Symbolication

## Problem Statement

Currently, the Firefox Profiler exporter creates library information through frame-by-frame symbolication during backtrace processing. This is expensive and unnecessary since we already have all the required library data available in `self.data.binaries` and `self.data.address_space_maps`.

## Solution: Direct Library Processing

### Approach: Initialize All Libraries Upfront

**Key Insight**: We can provide all library information to Firefox Profiler without doing any per-frame symbolication by processing the available library data directly.

### Implementation Plan

**1. Modify Exporter Initialization**
```rust
impl FxprofExporter {
    fn new(data: &Data, ...) -> Self {
        let mut exporter = Self {
            // ... existing fields ...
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
}
```

**2. Eliminate Frame-Based Library Resolution**
```rust
fn resolve_frame_handle(&mut self, frame: &Frame, inline_depth: usize) -> FrameHandle {
    let address = frame.address();

    // Remove this line - no more per-frame library resolution:
    // let _lib_handle = self.resolve_library(frame.library());

    // Just create frame with raw address
    let frame_handle = self.profile.handle_for_frame_with_address(
        self.thread,
        FrameAddress::InstructionPointer(address.raw()),
        CategoryHandle::OTHER,
        FrameFlags::empty(),
    );

    frame_handle
}
```

**3. Simplify Loader Frame Creation**
```rust
// In loader.rs - replace complex symbolication with minimal frames:
fn create_minimal_frame(address: u64) -> Frame {
    Frame::new_unknown(CodePointer::new(address))
    // No symbol resolution, no library string interning, no function names
}
```

### Benefits

1. **Massive Performance Improvement**: Eliminates expensive per-frame symbolication
2. **Same Library Information**: Firefox Profiler gets identical library metadata and mappings
3. **Simpler Code**: Separates library processing from frame processing
4. **Maintains Accuracy**: Uses the same `binaries` and `address_space_maps` data sources

### Library Information Sources

**Available Data:**
- `self.data.binaries: HashMap<String, Arc<BinaryData>>` - Binary metadata, build IDs, debug info
- `self.data.address_space_maps: RangeMap<Region>` - Memory region mappings (final state)
- `self.data.architecture: String` - System architecture

**Library Processing:**
```rust
fn create_library_from_binary_data(&mut self, library_path: &str, binary_data: &BinaryData) -> LibraryHandle {
    let name_str = get_basename(library_path);

    let debug_id = binary_data
        .build_id()
        .map(|build_id| DebugId::from_identifier(build_id, true))
        .unwrap_or_else(DebugId::nil);

    let code_id = binary_data
        .build_id()
        .map(|id| id.iter().map(|b| format!("{:02x}", b)).collect::<String>());

    let lib_handle = self.profile.add_lib(LibraryInfo {
        name: name_str.to_string(),
        debug_name: name_str.to_string(),
        path: library_path.to_string(),
        debug_path: library_path.to_string(),
        debug_id,
        code_id,
        arch: Some(self.data.architecture.clone()),
    });

    lib_handle
}
```

### Timing Considerations

**Mapping Timing**: Library mappings will reflect the final memory layout (as captured in `address_space_maps`) rather than the precise temporal sequence. This is acceptable because:

1. The current code already works this way
2. Firefox Profiler is designed to handle this scenario
3. The library information accuracy is preserved
4. Most profilers work with final-state library mappings

### Expected Outcome

- **No symbolication overhead** during loading
- **Identical Firefox Profiler output** with full library information
- **Raw addresses** in frames with proper library mappings for resolution
- **Significantly faster processing** while maintaining accuracy

This approach achieves the goal of eliminating expensive symbolication while providing Firefox Profiler with all the library information it needs for accurate address resolution.