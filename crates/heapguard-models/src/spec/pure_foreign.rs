//! The pure foreign functions of crates, by their crate and name (the functions of the C library
//! match by their symbol instead,
//! [`is_pure_c_library_function`](crate::is_pure_c_library_function)).

use super::{Model, ModelSpec, ModelTarget, PureCondition};

/// Never uses the heap.
const PURE: Model = Model::Pure(PureCondition::Always);

/// The foreign functions that use no heap, by their crate and name, whatever ABI declares them:
/// the marker that `alloc` calls before each allocation to keep the allocator shim required, the
/// SIMD kernels of `blake3`, which hash caller buffers, and the reads of the stack pointer and of
/// the stack direction of `psm` (a register move or a constant, in the assembly of each
/// architecture; `psm` declares them `extern "sysv64"` on x86-64).
pub(super) const FOREIGN_SPECS: &[ModelSpec] = &[
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "alloc",
            name: "__rust_no_alloc_shim_is_unstable_v2",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_compress_in_place_avx512",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_compress_in_place_sse41",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_compress_in_place_sse2",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_compress_xof_avx512",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_compress_xof_sse41",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_compress_xof_sse2",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_hash_many_avx512",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_hash_many_avx2",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_hash_many_sse41",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_hash_many_sse2",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_hash_many_neon",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "blake3",
            name: "blake3_xof_many_avx512",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "psm",
            name: "rust_psm_stack_pointer",
        },
        PURE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "psm",
            name: "rust_psm_stack_direction",
        },
        PURE,
    ),
];
