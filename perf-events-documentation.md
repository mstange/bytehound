# Bytehound Perf Events Integration Documentation

## Overview

The bytehound preload library integrates with Linux's `perf_event_open` syscall to enable efficient dynamic address space monitoring during memory profiling. This integration serves as an optimization for maintaining accurate stack unwinding information by detecting when new executable memory regions are mapped into the process.

## Use Cases

The primary use case for perf events in bytehound is **dynamic address space monitoring** during memory profiling [Proof 1]. The system needs to detect when new executable memory regions are mapped into the process, which requires updating the unwinding information to maintain accurate stack traces during allocation tracking [Proof 2].

## Modes of Operation

Bytehound operates in two distinct modes for address space monitoring:

### 1. Perf Events Mode (Default)
When `use_perf_event_open = true` (the default setting) [Proof 3], the library uses Linux `perf_event_open` syscall to monitor memory mapping events. This mode is more efficient as it only triggers address space reloads when actual changes occur [Proof 4].

### 2. Fallback Mode
When `use_perf_event_open = false`, the system falls back to using `dl_iterate_phdr` to poll for changes in loaded libraries [Proof 5]. This mode is less efficient as it must check for changes on every stack unwind operation.

## Input Configuration

### Environment Variable Control
The perf events functionality is controlled by the environment variable `MEMORY_PROFILER_USE_PERF_EVENT_OPEN` [Proof 6], which accepts a boolean value with a default of `true` [Proof 7].

### Perf Event Initialization
The system initializes perf events with specific configuration [Proof 8]:
- Monitors any CPU (`.any_cpu()`)
- Uses software dummy event source (`EventSource::SwDummy`)
- Opens the perf event interface for monitoring

### Monitored Event Types
The system specifically monitors two types of perf events:

1. **Mmap2 Events**: Memory mapping events for executable regions [Proof 9]
2. **Lost Events**: Indicates that some events were dropped by the kernel [Proof 10]

## Output and Effects

### Address Space Reloads
When relevant perf events are detected, the system triggers address space reloads [Proof 11]. These reloads update the internal memory mapping information necessary for accurate stack unwinding.

### Internal Event Generation
Address space reloads generate internal `AddressSpaceUpdated` events [Proof 12] that contain:
- Timestamp of the update
- Updated memory maps
- Information about new binaries

### Event Filtering Logic
The system applies strict filtering to mmap2 events, only processing those that meet all criteria [Proof 13]:
- Filename is not "//anon" (not anonymous memory)
- Inode is not 0 (has backing file)
- Protection includes executable permission (`PROT_EXEC`)

## Implementation Architecture

### Primary Implementation Location
The core perf events functionality is implemented in `preload/src/unwind.rs`, specifically in lines 232-293 [Proof 14].

### External Dependencies
The implementation relies on the external `perf_event_open` crate from the not-perf library [Proof 15].

### Thread Safety
Concurrent access to perf events is managed using `SpinLock<Perf>` [Proof 16], ensuring thread-safe operations in the multi-threaded profiling environment.

### Error Handling
The system implements graceful fallback behavior - if perf_event_open initialization fails, it logs a warning but continues operation [Proof 17].

### Architecture Support
Perf events are supported across multiple architectures: AMD64, ARM, AArch64, and MIPS64, though MIPS64 requires a kernel patch [Proof 18].

## Performance Benefits

The perf events integration provides significant performance benefits by eliminating the need to poll for address space changes on every allocation. Instead, the system reactively updates only when the kernel notifies it of relevant memory mapping changes, reducing overhead in the critical allocation tracking path.

---

## Appendix: Code Proofs

### Proof 1: Primary Use Case - Dynamic Address Space Monitoring
**File**: `preload-library-analysis.md:41`
```
- Complex unwinding with perf_event_open support
```

### Proof 2: Address Space Reload Trigger
**File**: `preload/src/unwind.rs:275-278`
```rust
Event::Mmap2( ref event ) if event.filename != b"//anon" && event.inode != 0 && event.protection & libc::PROT_EXEC as u32 != 0 => {
    debug!( "New executable region mmaped: {:?}", event );
    reload_address_space = true;
},
```

### Proof 3: Default Configuration Setting
**File**: `preload/src/opt.rs:44`
```rust
use_perf_event_open: true,
```

### Proof 4: Perf Events Mode Implementation
**File**: `preload/src/unwind.rs:370-371`
```rust
if let Some( ref perf ) = PERF {
    reload_if_necessary_perf_event_open( perf )
```

### Proof 5: Fallback Mode Implementation
**File**: `preload/src/unwind.rs:372-373`
```rust
} else {
    reload_if_necessary_dl_iterate_phdr( &mut unwind_state.last_dl_state )
```

### Proof 6: Environment Variable Configuration
**File**: `preload/src/opt.rs:136`
```rust
"MEMORY_PROFILER_USE_PERF_EVENT_OPEN"       => &mut opts.use_perf_event_open,
```

### Proof 7: Default Value True
**File**: `preload/src/opt.rs:44`
```rust
use_perf_event_open: true,
```

### Proof 8: Perf Event Initialization Configuration
**File**: `preload/src/unwind.rs:240-243`
```rust
let perf = Perf::build()
    .any_cpu()
    .event_source( EventSource::SwDummy )
    .open();
```

### Proof 9: Mmap2 Event Monitoring
**File**: `preload/src/unwind.rs:275`
```rust
Event::Mmap2( ref event ) if event.filename != b"//anon" && event.inode != 0 && event.protection & libc::PROT_EXEC as u32 != 0 => {
```

### Proof 10: Lost Event Monitoring
**File**: `preload/src/unwind.rs:279-282`
```rust
Event::Lost( _ ) => {
    debug!( "Lost events; forcing a reload" );
    reload_address_space = true;
},
```

### Proof 11: Address Space Reload Trigger
**File**: `preload/src/unwind.rs:287-289`
```rust
if reload_address_space {
    reload();
}
```

### Proof 12: Internal Event Generation
**File**: `preload/src/unwind.rs:262-266`
```rust
crate::event::send_event( crate::event::InternalEvent::AddressSpaceUpdated {
    timestamp,
    maps: update.maps,
    new_binaries: update.new_binaries
});
```

### Proof 13: Event Filtering Criteria
**File**: `preload/src/unwind.rs:275`
```rust
Event::Mmap2( ref event ) if event.filename != b"//anon" && event.inode != 0 && event.protection & libc::PROT_EXEC as u32 != 0 => {
```

### Proof 14: Implementation Location Check
**File**: `preload/src/unwind.rs:232-234`
```rust
if !opt::get().use_perf_event_open {
    return;
}
```

### Proof 15: External Dependency Declaration
**File**: `preload/Cargo.toml:39-41`
```toml
[dependencies.perf_event_open]
git = "https://github.com/koute/not-perf.git"
rev = "911723c"
```

### Proof 16: Thread Safety Implementation
**File**: `preload/src/unwind.rs:222`
```rust
static mut PERF: Option< SpinLock< Perf > > = None;
```

### Proof 17: Error Handling and Graceful Fallback
**File**: `preload/src/unwind.rs:251-253`
```rust
Err( error ) => {
    warn!( "Failed to initialize perf_event_open: {}", error );
}
```

### Proof 18: Architecture Support Documentation
**File**: `README.md:20`
```
* Supports AMD64, ARM, AArch64 and MIPS64 architectures (where MIPS64 requires a tiny out-of-tree kernel patch for `perf_event_open`)
```