# The tuned library's patches

`oneios-tool build ikernel gpu --gpu-parts tuned` applies these after every other series (iDroid's at the pin, the iKernel
runtime overlays, the userland overlays) and builds a second `libreims_vgpu.so` from them. The stock library is built
without them. [docs/gpu.md](../../../../docs/gpu.md#the-tuned-library-base-galaxy-s25) says how a phone chooses one. The
builder keeps each patch as a separate commit; a changed patch prepares the trees again.

For iDroid `1a7bdada`, Metal2Vulkan `2d78d33a` and Reims `3b899cbd`:

| Patch | iDroid | What it does |
|---|---|---|
| `metal2vulkan/0001` | [`820e8b52`](https://github.com/tiann/iDroid/commit/820e8b520d904efaf17154fd193f9e0668c656df) #5478 | a scratch picture (Memoryless) is not cleared once more when it is made |
| `metal2vulkan/0002` | [`f538c79b`](https://github.com/tiann/iDroid/commit/f538c79b81bbcf0d113a20f824286775c42375fa) #5372 | Private memory in units of 32 MiB, kept through 4096 events |
| `metal2vulkan/0003` | [`6e09dc81`](https://github.com/tiann/iDroid/commit/6e09dc8155e80322b8ed9a7c2758c1c8f988ef3f) #5381 | units of 64 MiB, two of them ready, kept for ten quiet seconds |
| `metal2vulkan/0004` | [`acbb79d0`](https://github.com/tiann/iDroid/commit/acbb79d0b2a7d3ddad5302bbd4bbdb3c1c4cd01c) #5504 | a large pipeline cache is saved after small growth too |
| `metal2vulkan/0005` to `0007` | [`c265f1a5`](https://github.com/tiann/iDroid/commit/c265f1a531ebad1759d4388e0201b9f03177d925) #5366 | the cache folder also knows what earlier runs needed: contents for a draw's bindings, line and point pipelines; no helper thread while others compile |
| `metal2vulkan/0008` | [`e8873bad`](https://github.com/tiann/iDroid/commit/e8873badb4c71039fdcacac4c420ad703d0c2047) #5382 | read translations stay in memory, bounded |
| `metal2vulkan/0009` | [`97075175`](https://github.com/tiann/iDroid/commit/97075175fdfde71d14aa6d962f1aac5e7caa6b51) #5402 | the last run's translations are read ahead while nothing else is made |
| `metal2vulkan/0010`, `reims-vgpu/0002` | `acbb79d0` #5504 | a pass leaves out trailing scratch colours that none of its draws uses |
| `metal2vulkan/0011` | [`3ea89361`](https://github.com/tiann/iDroid/commit/3ea8936143dfc864b61fe2102fab09e0b7440165) #5522 | the wide-colour form of a pipeline is made only where one is used |
| `metal2vulkan/0012` | [`6632136d`](https://github.com/tiann/iDroid/commit/6632136d34e4dee5581d002e1c34e09ad8f3e3db) #5787 | scratch colours stay on the chip on Turnip as well |
| `metal2vulkan/0013` | [`3a4a6fef`](https://github.com/tiann/iDroid/commit/3a4a6fefbfbe20a9d3f36fcab4a240d293924c2c) #5788 | no permanent CPU mapping of every allocation on Turnip |
| `metal2vulkan/0014` | [`ba5bdf6f`](https://github.com/tiann/iDroid/commit/ba5bdf6f6ba0cbccfb0bbe1f8c30d2e3ea3f3b5f) #6026, its second patch | the same for Core Animation's scratch, which also has the read usage |
| `reims-vgpu/0001` | [`84f5bd0c`](https://github.com/tiann/iDroid/commit/84f5bd0c3d301cdd6f35f0999e324b8baf33675d) #5443 | command buffers that begin with waits or end with signals go to the two decode threads |
| `metal2vulkan/0015`, `0016`, `reims-vgpu/0003` | OneiOS | what 0010 has to take along here (the render constants, the words rule), and tests |
| `metal2vulkan/0017`, `reims-vgpu/0004` | OneiOS [#708](https://github.com/akshaynexus/OneiOS/pull/708) | `rvg_android_reclaim_unused`: when memory gets short the GPU host gives back what the library holds unused, and its allocator's free pages |
| `metal2vulkan/0018` | OneiOS #708 | memory beyond a class's reserve and 64 MiB goes back after three seconds unused, also while the screen moves |
| `reims-vgpu/0005` | OneiOS #708 | a shared buffer's changes are picked out eight bytes at a time |
| `reims-vgpu/0006` | OneiOS #708 | writing large ones back is split over up to four threads, where the pages cannot overlap |
| `reims-vgpu/0007` | OneiOS #708 | after compute work only the buffers that its shader can write are compared |

On Turnip each buffer and surface that iOS shares with the GPU is a copy, and the CPU compares the two after the work. The
last three make that cheaper. #708 went into upstream's `main` after 0.1.129 (`75fdb6be`); its author measured on a Galaxy
S24 Ultra that 77 % of the GPU host's CPU time in a long compute job went into that comparison, and saw 0004 give memory
back there. Left out of it: the
import of iOS's surface files without a copy, since Turnip takes them without cache coherence; a larger shared region; and a
faster clock during an app's compute work.

Adapted where they met OneiOS's own changes: 0010 keeps the undefined load of a whole-window pass and the mask of colours
read by copy; 0011 and 0009 the lookups of the later overlays. iDroid #5786 is left out, since it needs functions of a
newer Metal2Vulkan.

**Tested on a computer only.** Every test ran in a process of its own on a software Vulkan driver (lavapipe, Mesa 25.2),
with and without the patches:

| Library | Tests | Fail without the patches | Fail with them |
|---|---:|---:|---|
| metal2vulkan-runtime (`--cfg m2v_cpu_icd`) | 2005 | 57 of 1989 | 72: nearly the same, 15 that name the old pool sizes and pass once the pool has them, a rule on source text that the new tests in `cache.rs` break, and one on a slow machine only, with and without the patches |
| reims-vgpu (`--features testkit`) | 2044 | 9 of 2043 | the same 9 |

Those that fail without the patches are timing tests on a slow computer and differences of the software driver.
