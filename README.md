
# Hexagon minivm

A Rust implementation of the
[Hexagon Virtual Machine specification](https://docs.qualcomm.com/bundle/publicresource/80-NB419-3_REV_A_Hexagin_Virtual_Machine_Specification.pdf)
([mirror](https://archive.is/yzlri)).
The Hexagon VM is a type-1 hypervisor and portability layer for Qualcomm
Hexagon DSPs.

## Status

minivm boots SMP Linux. On QEMU's `qcs6490-cdsp` machine it takes the place
of the firmware in the Hexagon Linux howto: the kernel brings up all six
CPUs, unpacks its initramfs, runs `/init` through its service scripts and
gives an interactive shell; `poweroff` shuts the machine down and QEMU exits
with status 0.

The guest tests, which exercise individual VM operations (the `trap1`
calls, TLB management, interrupt delivery, user-mode exceptions, several
virtual processors, timeouts), pass on the `virt` machine and on
hexagon-sim, the reference simulator, except that `test_mmu`'s result cannot
be read on hexagon-sim (see `sim-guest-tests` below).

The QEMU results are checked against the QEMU of the 23.1.2 Hexagon
toolchain release (tag `hexagon-sysemu-28-sept-2026` of
<https://github.com/qualcomm/qemu>), and hexagon-sim is the one in Hexagon
SDK 6.4.0.2 (tools 19.0.04).

What it does not do:

- **Linux on the `virt` machine is untested.** The kernels at hand for that
  machine reject its device tree with other firmware too, so there was
  nothing to compare against.
- **No scheduler.** Every virtual CPU is pinned to its own hardware thread,
  so a guest cannot have more virtual CPUs than it has threads. This image
  has room for sixteen threads and four guests, which share the machine by
  partitioning it (see "Several guests"), not by taking turns.
- **V68- and V81-family cores are tested.** V85 has been exercised on QEMU's
  `sm8975-nsp` machine. Other revisions are allowed to boot, but have not yet
  received the same validation.
- **No single-stepping** of the guest (`GSSR.SS` is ignored), and the PMU
  calls are accepted and ignored.
- **Real hardware is untested.** It has run on QEMU and hexagon-sim only.
  The L2 QoS and ECC registers are left as they are.

## How it works

The machine starts minivm as firmware, with a device tree pointer in r1:r0
and the guest already loaded. minivm is linked at `0xff000000` and finds out
at run time where it was loaded. Its ELF load address defaults to
`0x88f00000`, which suits the QCS6490 CDSP machine; pass
`MINIVM_LOAD_ADDR=<address>` to `make minivm` to use another machine's
firmware location.

Each virtual CPU is pinned to one hardware thread for life. A thread with
nothing to run waits in an idle loop. The guest's interrupt enable is
virtual: the core's own interrupts stay on whenever the guest runs, and
device interrupts are posted to a virtual interrupt controller. A thread
that must notice something is sent core interrupt 0, which is steered to it
with `iassignw`. One lock guards all monitor state.

Every event enters through `src/entry.S`. The three a guest takes most
(`vmsetie`, which is every interrupt disable and enable; `vmrte`, which ends
every event; and a guest's `trap0`, which is forwarded to it as an event) are
finished there, in a few packets with only the registers they need saved,
and hand over to the Rust handlers in `src/traps.rs` whenever a case is not
plain. The rest are saved in full and
handled in Rust. Control registers the monitor never changes (`GP`, `UGP`,
`M0`/`M1`, `CS0`/`CS1`, `FRAMELIMIT`/`FRAMEKEY`, `CCR`, DMA state) are left
in the hardware thread and loaded only when a virtual CPU first runs.

At reset minivm invalidates the caches and turns the L1 caches on, unless
the loader left them on, in which case they may hold its writes and are
left alone. It then sizes the L2 from the config table and makes it
write-back. The guest's `vmcache` requests are carried out on
whole caches.

### Several guests

Given a device tree with an `/hvm` node, minivm runs one guest for each of
its children, side by side. Without one it runs a single guest that owns
everything, as it always has. A guest is given what its node lists, and
nothing else:

```dts
hvm {
    guest0 {
        hvm,cpus = <0 1>;                        /* its hardware threads */
        hvm,entry = <0xa0000000>;                /* where it is loaded and entered */
        hvm,dtb = <0x8a000000>;                  /* its own device tree, for r0 */
        hvm,memory = <0xa0000000 0x4000000>;     /* <base size> pairs: RAM */
        hvm,mmio = <0x10000000 0x1000>;          /* <base size> pairs: devices */
        hvm,interrupts = <47>;                   /* L2VIC lines */
    };
    guest1 { /* ... */ };
};
```

All numbers are single cells, so physical addresses below 4G. `hvm,dtb` is
optional (r0 is 0 without it); the others, except `hvm,mmio` and
`hvm,interrupts`, are required.

What that means for a guest:

| | |
|--|--|
| Hardware threads | Its virtual CPUs run on those and only those. It sees them as virtual CPUs 0, 1, ... in order, whichever threads they are, and `vmgetinfo` reports them as a mask of the lowest bits. Its `vmstart` fails once they are all in use. |
| Memory and devices | Every translation minivm installs is confined to the guest's `hvm,memory` and `hvm,mmio` ranges, whatever page table it builds, and so is every page-table walk it asks for (RAM only: minivm never reads a guest's device registers). A large page that reaches outside them is cut down to a smaller one that does not; the part outside is a page fault, as unmapped memory is. |
| Interrupts | It can enable and receive only the L2VIC lines in `hvm,interrupts`, delivered as the same virtual interrupt numbers as before (32 + line). The timer line is minivm's. |
| Other guests | It cannot name their virtual CPUs (`vmintop` post to one fails) or share their address spaces (ASIDs are per guest), and its `vmgettime`/`vmsettime` state is its own. |
| Stopping | A guest ends when its last virtual CPU stops; its threads then idle for good and its interrupt lines go quiet. The others carry on. The machine exits when the last guest has ended, with the strongest status any virtual CPU stopped with. |

minivm refuses to start (and says why, while it can still print) unless the
guests are a partition of the machine: every thread exists and is in one
guest; no memory or device range is in two guests, or reaches minivm's own
memory or its interrupt controller; the entry and device tree are in the
guest's memory; and no L2VIC line is in two guests or is the timer's.

Not isolated, because the hardware does not allow it: the caches and TLB are
shared (so a guest can slow another down, and `vmcache` cleans whole caches),
as are the 128 address-space IDs (a guest that creates enough address spaces
can starve another of them), and anything that can do DMA can reach all of
memory. All L2VIC interrupts are taken on hardware thread 0, whichever guest
owns it.

### What it takes from the device tree

Everything else about the platform comes from the core's config table, so
the device tree only has to say what that cannot:

| Where | What |
|-------|------|
| `/chosen/hvm,guest-entry` | Physical address the guest image is loaded and entered at. Without it, the start of the first `/memory` node; without a device tree, `0xa0000000`. |
| `/chosen/hvm,l2vic-level-lines` | L2VIC lines to configure level triggered, active high, one cell each. The others are edge triggered, on a rising edge. |
| `/reserved-memory`, or a memory reservation | Must cover minivm's own image if any `/memory` node does, or minivm stops: the guest would take that memory for its own. |
| `/cpus/cpu@0`: `d-cache-size`, `d-cache-line-size`, `d-cache-sets` | L1 data cache geometry, which the by-index cache operations need. Without them, a default geometry (8 ways, 32-byte index steps), grown to the size the config table gives. |
| `next-level-cache` of `/cpus/cpu@0`: `cache-size` | L2 size, used only when the config table does not give one. |
| A node compatible with `arm,pl011` | The monitor's console. Without one, semihosting, until the guest starts. |

The device tree itself is passed to the guest in r0, unchanged.

| File | Purpose |
|------|---------|
| `src/entry.S` | Vectors, startup for the boot thread and the others, idle loop |
| `src/context.S` | Register save and restore around every exception |
| `src/arch.S` | The privileged instructions and registers Rust code uses, one small function each (`src/arch.rs` wraps them) |
| `src/semihosting.S` | The simulator's semihosting trap |
| `src/main.rs` | Boot: discovery, device tree, starting the guest |
| `src/mon.rs` | Virtual CPUs, virtual interrupt controller, what runs next |
| `src/traps.rs` | The `trap1` interface, TLB fills, events forwarded to the guest |
| `src/hwint.rs` | L2VIC, the QTIMER behind `vmtimerop`, wake-up interrupts |
| `src/cache.rs` | Cache sizing at boot and the guest's `vmcache` requests |
| `src/console.rs` | The monitor's own output |

The workspace crates under `crates/` hold logic with host-runnable unit
tests. The monitor uses `minivm-types` (register layouts, constants) and
`minivm-mem` (ASID table, guest page-table walks, TLB entry format), which
shares the one hardware-TLB representation in `minivm-types`.

## Building

### Prerequisites

- The Rust nightly pinned in `rust-toolchain.toml` (for `-Zbuild-std`)
- `hexagon-unknown-none-elf-ld.lld` on `PATH` (from a Hexagon LLVM
  toolchain), or `CC` set to a Hexagon clang for `make`
- A clang that targets Hexagon, as `clang` on `PATH` or in `CLANG`.
  `build.rs` uses it to assemble the `.S` files; Rust's inline assembly is
  not stable on Hexagon, so none of the monitor's assembly is written with
  `asm!` or `global_asm!`.

```bash
make minivm          # release build: target/hexagon-unknown-none-elf/release/minivm
make minivm-debug    # debug build
```

## Running Linux

Get `vmlinux` and `initrd` as the Hexagon Linux howto describes, and use
minivm as the firmware:

```bash
qemu-system-hexagon -M qcs6490-cdsp -bios ./minivm \
    -kernel vmlinux -initrd initrd \
    -append 'console=ttyAMA0 mem=240M lpj=89124080 rdinit=/init' \
    -nographic -serial mon:stdio
```

minivm prints a few lines about what it found, then the kernel log follows.
Press Enter at `Please press Enter to activate this console.` for a shell.

On a QEMU whose `qcs6490-cdsp` machine does not take `-bios`, install minivm
under the name it looks for and point `-L` at it:

```bash
mkdir fw && cp minivm fw/hexagon_loadlinux_qcs6490_cdsp
qemu-system-hexagon -M qcs6490-cdsp -L $PWD/fw -dtb qcs6490-cdsp.dtb \
    -kernel vmlinux -initrd initrd -nographic -serial mon:stdio
```

## Testing

### Everything, from prebuilt downloads

```bash
make check
```

runs what CI runs (`.github/workflows/minivm-test.yml`) with nothing built
but minivm: `scripts/fetch-deps.sh` downloads the CodeLinaro Hexagon
toolchain (cross linker, clang, and the `qemu-system-hexagon` the howto
uses) and the howto's kernel and initramfs into `.deps`, checking each
against a pinned SHA-256. Then come the host unit tests, the guest tests
and two Linux boots (`LINUX_BOOT_REPEAT`). It needs `curl`, `zstd`,
`python3` and rustup; the QEMU binary is built for Ubuntu 22.04 and wants
the shared libraries the workflow installs. `make deps` only downloads.
`make check` removes prior guest-test result stamps before running, so changing
QEMU or its flags cannot silently reuse an older pass.

### Linux boot test

Boots Linux as above, checks the CPU count from the shell, runs a loop of
one-second sleeps and a burst of parallel fork/exec, and powers off:

```bash
make linux-boot QEMU=/path/to/qemu-system-hexagon KERNEL=vmlinux INITRD=initrd
```

`tests/linux_boot.py --repeat N` does it N times over, which is the way to
look for races.

### Guest tests

Small guests, run with minivm as the `virt` machine's kernel. They need
`clang` with the Hexagon target, `llvm-objcopy` and `qemu-system-hexagon`.
The `tests/*.S` ones are assembly. The `tests/hvm/*.c` ones are C, on a
small runtime (`tests/hvm/crt.S`, `lib.c`) that turns events into calls to
C, and check the interface operation by operation:

| Test | Covers |
|------|--------|
| `hvm_funcs` | the simple `trap1` calls, events from kernel and user mode, `trap1` from user mode and unassigned `trap1` numbers |
| `hvm_intop` | every `vmintop` operation, delivery as an event |
| `hvm_smp` | `vmstart`/`vmstop` on every thread, interrupts between CPUs, shared interrupt routing, the timer |
| `hvm_mmu` | every page size, `vmclrmap`, permission and user faults |
| `hvm_varadix` | the same through variable-radix tables (`vmnewmap` type 3), every leaf size from 4K to 16M, and the maps `vmnewmap` refuses |
| `hvm_timer` | a timeout on every CPU at once, 256 times each |
| `multi_guest` | two guests at once (`tests/mg_guest.S` built for two addresses, `tests/multi_guest.dts`): each sees only its own threads, memory and interrupt lines, and the other guest's are out of reach; one stops while the other carries on |

On QEMU, `hvm_timer` sees wake-ups milliseconds late, from QEMU running
the guest's CPUs on host time, so it only fails one later than a second;
on hexagon-sim the latest is about 13us.

```bash
make guest-tests
```

`multi_guest` needs `dtc` too (package `device-tree-compiler`). Or the
assembly ones through cargo (missing tools are reported as errors):

```bash
cargo test -p minivm-guest-tests --target x86_64-unknown-linux-gnu
```

The same tests run on hexagon-sim from a Hexagon SDK (set `HEXAGON_TOOLS`
to its `Tools` directory):

```bash
make sim-guest-tests
```

hexagon-sim loads one ELF, so `scripts/add_segment.py` adds each guest to a
copy of minivm as an extra segment. The simulator does not clear memory the
ELF does not cover, which the C runtime clears itself. `test_mmu` is not among them: it prints
PASS or FAIL from user mode, out of a page the simulator's semihosting cannot
translate, so nothing shows which.

A flat guest image is loaded at `0xa0000000` and entered there under an
identity map:

```bash
qemu-system-hexagon -M virt -bios none -nographic \
    -kernel ./minivm \
    -device "loader,addr=0xa0000000,file=./guest.bin"
```

`-bios none` keeps QEMU from loading its bundled firmware. The machine
needs RAM at minivm's load address, which the default 4G provides.

### Trap latency

`tests/bench/trap_bench.c` is a guest that times a virtual instruction by
executing it 256 times back to back between two reads of the core's pcycle
counter. The same source also builds as a guest of hexagon-hypervisor, which
makes the numbers comparable. Both run on hexagon-sim with `--timing`, which
models the pipeline and the caches; it is slow (a couple of minutes).

```bash
export HEXAGON_TOOLS=/opt/Hexagon_SDK/6.7.0.0/tools/HEXAGON_Tools/21.0.04/Tools
make trap-bench                                   # minivm
H2_DIR=../hexagon-hypervisor tests/bench/h2.sh    # hexagon-hypervisor
```

The guest reads the counter itself, which minivm allows. Average pcycles per call, trap and return, hexagon-sim v81 `--timing`
(`trap0evt` is a `trap0` taken as an event and its handler returning with
`vmrte`; `vmsetie` is the mean of one disable and one enable):

| Operation | hexagon-hypervisor | minivm before | minivm |
|-----------|-------------------:|--------------:|-------:|
| `vmsetie` | 146 | 460 | 80 |
| `trap0evt` | 272 | 875 | 134 |
| `vmtimerop` (get time) | 138 | 895 | 243 |
| `vmintop` (no-op) | 137 | 384 | 240 |
| `vmgetinfo` | 129 | 388 | 230 |
| `vmversion` | 97 | 365 | 200 |
| `vmgetie` | 99 | 365 | 200 |
| `vmvpid` | 97 | 367 | 202 |
| `vmsetvec` | 118 | 371 | 205 |
| `vmyield` | 115 | 364 | 198 |
| `vmgetregs` | 98 | 365 | 202 |
| TLB miss, per load (minivm only) | | 662 | 481 |

`vmsetie`, `vmrte` and a guest's `trap0` are what Linux and Zephyr do most
(every irq disable and enable, every event return, every system call), and
those are the ones finished in assembly. The rest go through Rust; the
ones from `vmversion` down run only at boot, or rarely, in either OS. `vmtimerop` is read on every `ktime_get` and
`k_cycle_get`; it reads the core's TIMER registers, not the QTimer frame.

### Host unit tests

```bash
cargo test --workspace --exclude minivm --exclude minivm-guest-tests \
    --target x86_64-unknown-linux-gnu
```

### Debugging

Start QEMU with `-s -S` and attach LLDB:

```bash
lldb target/hexagon-unknown-none-elf/release/minivm -o 'gdb-remote localhost:1234'
```

Once the guest is running, minivm reports a fatal error of its own on the
machine's PL011 before stopping every hardware thread; QEMU then exits with
status 1.

## License

This project is [licensed](LICENSE) under the BSD 3-clause "Clear" license.
