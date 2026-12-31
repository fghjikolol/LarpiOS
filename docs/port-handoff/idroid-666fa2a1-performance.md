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
