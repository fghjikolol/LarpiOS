# iDroid's performance work after 1a7bdada

The [previous audit](idroid-1a7bdada.md) ends at `1a7bdada` (2026-12-26). iDroid made
[496 changes](https://github.com/tiann/iDroid/compare/1a7bdada05131e92e64c99215f5cbeb6381c6528...666fa2a1caaedbe0404ad2f207abed73b1f880b3)
up to `666fa2a1` (v0.15.1, 2026-12-31). This note covers the ones that make iOS start faster, run smoother or heat the
phone less, read for the base Galaxy S25 (SM8750, Adreno 830, Turnip). It is no audit of the others, and the pin stays
at `1a7bdada`.

The numbers are iDroid's own, most of them from an Adreno 840 phone at 120 Hz. OneiOS measured none of this:
host-tested only, no phone booted.

## Taken over: the engine

| Upstream | Change | OneiOS |
|---|---|---|
| [`56b12af0`](https://github.com/tiann/iDroid/commit/56b12af0f0b4bfe187130b7df68cde196947fc07) [#5298](https://github.com/tiann/iDroid/pull/5298) | publish the diagnostic data service a phone's boot waited 5 s for | `iokit.rs`, `add_virtual_services_for`. MobileGestalt looks for `AppleDiagnosticDataAccessReadOnly` and waits five seconds where there is none; backboardd asked at each start, and SpringBoard waits for backboardd. The service has no data, so the answer stays that there is no value. A Mac's device tree already says so. iDroid: 11.0 to 7.9 s to the Home Screen on a Galaxy S26 Ultra. Every phone |
| [`cbdea9df`](https://github.com/tiann/iDroid/commit/cbdea9df6323fe1ec65ac0928653227a4e170f58) [#5263](https://github.com/tiann/iDroid/pull/5263) | free a mutex's kernel entry when nobody waits at it | `bsd.rs`, `MutexBucket`. A process had 4096 places for the mutexes its threads ever waited at, and none was given back. The next one got `ENOMEM`, on which libpthread aborts (`mutexdrop`) or asks again without end (`mutexwait`), a busy loop. Now 256 buckets with an entry while there is a waiter or a handoff nobody took. An exec keeps the entries, a fork's child starts without. Every phone |
| [`02b8e063`](https://github.com/tiann/iDroid/commit/02b8e063f51ff186bd691ec6ffd2d472ddccd5e0) [#5193](https://github.com/tiann/iDroid/pull/5193) | retry a write once for a range made shareable, not for two seconds | `vm.rs`, `write_held`. A write that faults while its range moves is tried again after the move. The handler said so for two seconds after any move, so another fault at the same place, the program's own, ran again and again until the time was up. Now each thread is let through once per move. Every phone |
| [`6345d825`](https://github.com/tiann/iDroid/commit/6345d825cf9c6bbf6bb8a96f7d57a5f9887caa81) [#5682](https://github.com/tiann/iDroid/pull/5682) | let the Home Screen go before the sync daemons at start | `start_order.rs`, with the lists, times and rules of the C++. Base S25 only (`ONEIOS_START_ORDER=1`), off with `ikernel-features=-start-order`; [s25.md](../s25.md#base-s25-who-runs-first-while-ios-starts-2026-12-31). backboardd is not on the list of those that go first: OneiOS has it at nice -8 all the time |

## Taken over: the graphics library

Eleven changes, as patches of the [tuned library](../gpu.md#the-tuned-library-base-galaxy-s25), which only the base S25
uses: #5366, #5372, #5381, #5382, #5402, #5443, #5478, #5504, #5522, #5787, #5788 and the second patch of #6026. Which patch
is which, what had to be adapted and the test results are in
[its README](../../userland/metal/ikernel-patches/tuned/README.md).

## Taken over later: faults that a phone showed

The owner of a base Galaxy S25 reported on 2027-01-01 that the processor is busy and the memory full while iOS does
little, that videos in Safari and Reddit hang, and more ([s25.md](../s25.md#base-s25-what-was-reported-on-2027-01-01)). These
changes of iDroid answer faults that iKernel had as well. Every phone gets them.

| Upstream | Change | OneiOS |
|---|---|---|
| [`33f6a01d`](https://github.com/tiann/iDroid/commit/33f6a01d93d4b65697fae8eb4c17a75246f80217) [#5436](https://github.com/tiann/iDroid/pull/5436) | answer how much memory a process may use | `proc/memory.rs`, `memory_limit`. `memorystatus_control`'s question for a process's limit was answered with success and an untouched buffer. JavaScriptCore took what was in it, 128 MB in iDroid's tries, and collected garbage all the time. Now the limit RunningBoard set, else the system-wide one |
| [`da0407b6`](https://github.com/tiann/iDroid/commit/da0407b694b9131b84bc3bf3307aeb3324310d93) [#5575](https://github.com/tiann/iDroid/pull/5575) | a task's footprint is its own pages, not the pages it shares | `mig/memory.rs`, `Usage::split`. `TASK_VM_INFO` counted the shared cache, resident in every process, as the program's own. WebKit weighs its garbage by that number too. `proc_pid_rusage` now has the same footprint; it was zero |
| [`768271be`](https://github.com/tiann/iDroid/commit/768271be5f0e71d8ab5269c8ea24c6fe48e63544) [#5550](https://github.com/tiann/iDroid/pull/5550) | end an unanswered connect near its `TCP_CONNECTIONTIMEOUT` | `bsd_net.rs`, `connection_timeout`. The limit that Network.framework sets was taken and dropped: a connection that nobody answered hung for two minutes |
| [`a7a562ca`](https://github.com/tiann/iDroid/commit/a7a562ca772edb0d553d582ca9896df977efb505) [#5546](https://github.com/tiann/iDroid/pull/5546) | do not report a datagram socket's error as its end | `kevent.rs`, `error_is_the_end`, for `EVFILT_SOCK`. One error, as when the network changes, and Network.framework gave a QUIC connection up for good. The read and write filters had it right already |
| [`6e190c47`](https://github.com/tiann/iDroid/commit/6e190c47) [#5426](https://github.com/tiann/iDroid/pull/5426) | stop a thread for `thread_suspend` without overflowing its signal stack | `signals.rs`, `thread_suspend_port`, `handler_flags`. JavaScriptCore stops threads to collect garbage and ends the process when that fails. It failed for a thread that needed more than a second, as in a page fault while memory is short, and the signals that had piled up by then overwrote the stack. The signal that ends a thread also restarted the host call it was to end |
| [`704af1e7`](https://github.com/tiann/iDroid/commit/704af1e77371fca93351ef8ca6b6b5907b4c4ad9) [#5781](https://github.com/tiann/iDroid/pull/5781) | defer WebKit helpers behind idle daemons in jetsam | `proc.rs`, `pressure_tier_for`, `page_in_use`, `look_again_before`. Goes further here: below 12 percent of free memory the reserve for the way back to One UI counted as at risk on every phone with 12 GB, and the helpers of the page on the screen were ended first. Theirs are the last now, and only below 6 percent |
| [`0a58eb6d`](https://github.com/tiann/iDroid/commit/0a58eb6d1d4930a7f94410eaac766c3ff981719f) [#4715](https://github.com/tiann/iDroid/pull/4715) | arm a socket that was connected elsewhere | `kevent.rs`, `still_waiting`. A socket that another process connected was never heard |
| [`067936d2`](https://github.com/tiann/iDroid/commit/067936d230be3b8cf1c23f8d5813d24977548a0e) [#5325](https://github.com/tiann/iDroid/pull/5325) | answer host_statistics' load averages and CPU ticks | `mig.rs`, `host_statistics`; `mig/processor.rs`, `totals`. iOS and its monitor apps got two constants for the processor's load |
| [`6982bc1c`](https://github.com/tiann/iDroid/commit/6982bc1c1ce37bdfcefe41e9778b15db4c778ba9) [#5321](https://github.com/tiann/iDroid/pull/5321) | give back an ended process's IOSurface use counts | `iosurface.rs`, `Clients::uses`, `return_uses`. A program that is killed with a picture in use left it in use for good: its pool made another one, each time. The table here counts for every task, so none of iDroid's rules for a surface with too many holders are needed |

## Already here, or no gain on this phone

| Upstream | Change | OneiOS |
|---|---|---|
| [`3d94d3d6`](https://github.com/tiann/iDroid/commit/3d94d3d64b32bd23a4dfd4e7c2df9a70139c9e21) #6027 | only the last worker to park watches for work | iKernel's workers never watched: they sleep at once |
| [`d3f7f3df`](https://github.com/tiann/iDroid/commit/d3f7f3dff226086c8d5e4076ea20f6495c764de5) #5965 | a program starts on the fast cores | `home_cores::begin_launch` does it for apps. This phone's slower cores run at 3.53 GHz, and its kernel refuses the utilization clamp |
| [`66d971a5`](https://github.com/tiann/iDroid/commit/66d971a5d25953bc85facdf9aa9ce38aa4bff636) #5750 | no more than two swaps await the display | `ikernel-swap-pacing`, on by default |
| [`62705f51`](https://github.com/tiann/iDroid/commit/62705f51829114c9cfebbfad99109f5650e58e4e) #5850 | a thread that takes a fixed priority keeps its QoS class | Such a thread falls back to its program's own nice, -8 for the compositor and SpringBoard |
| [`84e45529`](https://github.com/tiann/iDroid/commit/84e45529a4a68ba0829c5d15f9a4e63450a4daba) #5395 | SpringBoard's cores come back when more are available again | `home_cores::Placement` keeps the thread's own cores, not the cpuset's of the moment |
| [`6a653d91`](https://github.com/tiann/iDroid/commit/6a653d91a3fe2c134936e06ba6e16841771de733) #5841, [`bc348b1c`](https://github.com/tiann/iDroid/commit/bc348b1c65c5fbaf74218d7ffc70cafa3442feef) #5593 | remember what the sealed volume lacks, and its folders' inodes | For a Mac's sealed volume |

## Does not apply here

- **Android's own display path**: #5318 (a second present queue), #5328 (hardware buffers) and #5483 (the composer's
  overlay). In Takeover the panel is OneiOS's, without SurfaceFlinger.
- **#5971** (background programs in Android's performance hints): the hint service is stopped in Takeover.
- **Fixes for Qualcomm's own driver**: #5540, #6025 and parts of #6026. This phone runs Turnip.
- **#6050** (fewer occupancy checks in shaders): for drivers without null descriptors. Turnip has them [I], so its
  shaders have no such checks.

## Left out, to be looked at again

| Upstream | Change | Why not now |
|---|---|---|
| [`2c626225`](https://github.com/tiann/iDroid/commit/2c6262255fbcf21084069d5780b9193c6674c628) #5233, [`9528080b`](https://github.com/tiann/iDroid/commit/9528080b51e4c946bc811effdd0b52d37b1be2bf) #5301 | GPU calls through shared memory, without a socket round trip | New protocol on both ends of a Rust port; not without a phone |
| [`df9f5722`](https://github.com/tiann/iDroid/commit/df9f5722b460d08635acc0d4458911d15738fd2f) #5338, [`69268d78`](https://github.com/tiann/iDroid/commit/69268d78ff679f7928ecbdcdc16482b9a1ee89d7) #5405 | Shared memory without a copy, and write protection in place of comparing | As above |
| [`39a38ac5`](https://github.com/tiann/iDroid/commit/39a38ac52d7bca4e792cd935636b45c48e538a13) #5840, [`e3ce045b`](https://github.com/tiann/iDroid/commit/e3ce045bfa2b9f52e087e3ad5397278a9fcb6cd4) #5967 | an exec keeps the shared cache mapped | Built on a loader that has gone another way here |
| [`c9464740`](https://github.com/tiann/iDroid/commit/c94647406fb2f609c358ba6bf8975f4b82fcdd8d) #5785, [`94db9aaa`](https://github.com/tiann/iDroid/commit/94db9aaaf77d9fe9d5be475943e797b01219587c) #5802 | Turnip: the order of reads in place | They change the functions that OneiOS's Mesa patches 0001 to 0004 change |
| [`064e5dc1`](https://github.com/tiann/iDroid/commit/064e5dc1cef64f868c82909af0d2245a9122936d) #5786 | read samples beside an attachment through its input | Needs a newer Metal2Vulkan |
| [`274c2aec`](https://github.com/tiann/iDroid/commit/274c2aecb2b5fbc4f757ca3262ff8ab309d38154) #5439 | pace swaps while the display is off | `screen-off-saver` and naps cover part of it on this phone |
| [`053cec82`](https://github.com/tiann/iDroid/commit/053cec82cbbd0ae9f9bcbfad2a6660e321b0383b) #5852 | the Home Screen keeps its icon views while pages move | A hook in SpringBoard; needs a look at 24B156 on the phone |

## Tests

`runtime/ikernel`: the new tests of the mutex entries, the start order and the calibration service, with the suites around
them. `runtime/xnuhost`, `oneios-switches`, `onebridges` and `oneios-phone`: the setting, the row and the catalog. The
graphics library: every test of both parts on a software driver, with and without the patches. No phone was booted.
