//! The specs of the Layer 1 allocator entry points: the primitives of `alloc::alloc` and of the
//! platform layer of `std`, the methods of the `Allocator` and `GlobalAlloc` traits and of their
//! implementations by `Global` and `System` (and by `allocator_api2`), the C allocator of `libc`,
//! and the allocator shims, by their link symbols and by their items (whose symbols the compiler
//! mangles).

use super::TyPattern::Adt;
use super::{Model, ModelSpec, ModelTarget, Platform, impl_of, item};
use crate::effects::HeapEffects;
use crate::terminals::AllocatorTerminalKind;

/// The terminal of `kind`, whose witness frame is `name`, with the effect `effect`.
const fn terminal(kind: AllocatorTerminalKind, name: &'static str, effect: HeapEffects) -> Model {
    Model::Terminal { kind, name, effect }
}

/// `alloc::alloc::alloc`: [`AllocatorTerminalKind::Alloc`].
const ALLOC: Model = terminal(
    AllocatorTerminalKind::Alloc,
    "alloc::alloc::alloc",
    HeapEffects::ALLOCATE,
);
/// `alloc::alloc::alloc_zeroed`: [`AllocatorTerminalKind::AllocZeroed`].
const ALLOC_ZEROED: Model = terminal(
    AllocatorTerminalKind::AllocZeroed,
    "alloc::alloc::alloc_zeroed",
    HeapEffects::ALLOCATE,
);
/// `alloc::alloc::realloc`: [`AllocatorTerminalKind::Realloc`].
const REALLOC: Model = terminal(
    AllocatorTerminalKind::Realloc,
    "alloc::alloc::realloc",
    HeapEffects::REALLOCATE,
);
/// `alloc::alloc::dealloc`: [`AllocatorTerminalKind::Dealloc`].
const DEALLOC: Model = terminal(
    AllocatorTerminalKind::Dealloc,
    "alloc::alloc::dealloc",
    HeapEffects::DEALLOCATE,
);
/// `alloc::alloc::box_free`: [`AllocatorTerminalKind::Dealloc`].
const BOX_FREE: Model = terminal(
    AllocatorTerminalKind::Dealloc,
    "alloc::alloc::box_free",
    HeapEffects::DEALLOCATE,
);
/// `alloc::alloc::exchange_malloc`: [`AllocatorTerminalKind::ExchangeMalloc`].
const EXCHANGE_MALLOC: Model = terminal(
    AllocatorTerminalKind::ExchangeMalloc,
    "alloc::alloc::exchange_malloc",
    HeapEffects::ALLOCATE,
);
/// `allocator::allocate`: [`AllocatorTerminalKind::AllocatorTrait`].
const ALLOCATOR_ALLOCATE: Model = terminal(
    AllocatorTerminalKind::AllocatorTrait,
    "allocator::allocate",
    HeapEffects::ALLOCATE,
);
/// `allocator::reallocate`: [`AllocatorTerminalKind::AllocatorTrait`].
const ALLOCATOR_REALLOCATE: Model = terminal(
    AllocatorTerminalKind::AllocatorTrait,
    "allocator::reallocate",
    HeapEffects::REALLOCATE,
);
/// `allocator::deallocate`: [`AllocatorTerminalKind::AllocatorTrait`].
const ALLOCATOR_DEALLOCATE: Model = terminal(
    AllocatorTerminalKind::AllocatorTrait,
    "allocator::deallocate",
    HeapEffects::DEALLOCATE,
);
/// `allocator::allocate`: [`AllocatorTerminalKind::GlobalAlloc`].
const GLOBAL_ALLOC_ALLOCATE: Model = terminal(
    AllocatorTerminalKind::GlobalAlloc,
    "allocator::allocate",
    HeapEffects::ALLOCATE,
);
/// `allocator::reallocate`: [`AllocatorTerminalKind::GlobalAlloc`].
const GLOBAL_ALLOC_REALLOCATE: Model = terminal(
    AllocatorTerminalKind::GlobalAlloc,
    "allocator::reallocate",
    HeapEffects::REALLOCATE,
);
/// `allocator::deallocate`: [`AllocatorTerminalKind::GlobalAlloc`].
const GLOBAL_ALLOC_DEALLOCATE: Model = terminal(
    AllocatorTerminalKind::GlobalAlloc,
    "allocator::deallocate",
    HeapEffects::DEALLOCATE,
);
/// `libc::malloc`: [`AllocatorTerminalKind::ForeignAlloc`].
const LIBC_MALLOC: Model = terminal(
    AllocatorTerminalKind::ForeignAlloc,
    "libc::malloc",
    HeapEffects::ALLOCATE,
);
/// `libc::calloc`: [`AllocatorTerminalKind::ForeignAlloc`].
const LIBC_CALLOC: Model = terminal(
    AllocatorTerminalKind::ForeignAlloc,
    "libc::calloc",
    HeapEffects::ALLOCATE,
);
/// `libc::aligned_alloc`: [`AllocatorTerminalKind::ForeignAlloc`].
const LIBC_ALIGNED_ALLOC: Model = terminal(
    AllocatorTerminalKind::ForeignAlloc,
    "libc::aligned_alloc",
    HeapEffects::ALLOCATE,
);
/// `libc::posix_memalign`: [`AllocatorTerminalKind::ForeignAlloc`].
const LIBC_POSIX_MEMALIGN: Model = terminal(
    AllocatorTerminalKind::ForeignAlloc,
    "libc::posix_memalign",
    HeapEffects::ALLOCATE,
);
/// `libc::realloc`: [`AllocatorTerminalKind::ForeignAlloc`].
const LIBC_REALLOC: Model = terminal(
    AllocatorTerminalKind::ForeignAlloc,
    "libc::realloc",
    HeapEffects::REALLOCATE,
);
/// `libc::free`: [`AllocatorTerminalKind::ForeignAlloc`].
const LIBC_FREE: Model = terminal(
    AllocatorTerminalKind::ForeignAlloc,
    "libc::free",
    HeapEffects::DEALLOCATE,
);
/// `__rust_alloc`: [`AllocatorTerminalKind::Alloc`].
const RUST_ALLOC: Model = terminal(
    AllocatorTerminalKind::Alloc,
    "__rust_alloc",
    HeapEffects::ALLOCATE,
);
/// `__rust_alloc_zeroed`: [`AllocatorTerminalKind::AllocZeroed`].
const RUST_ALLOC_ZEROED: Model = terminal(
    AllocatorTerminalKind::AllocZeroed,
    "__rust_alloc_zeroed",
    HeapEffects::ALLOCATE,
);
/// `__rust_realloc`: [`AllocatorTerminalKind::Realloc`].
const RUST_REALLOC: Model = terminal(
    AllocatorTerminalKind::Realloc,
    "__rust_realloc",
    HeapEffects::REALLOCATE,
);
/// `__rust_dealloc`: [`AllocatorTerminalKind::Dealloc`].
const RUST_DEALLOC: Model = terminal(
    AllocatorTerminalKind::Dealloc,
    "__rust_dealloc",
    HeapEffects::DEALLOCATE,
);

/// The specs of the allocator terminals.
pub(super) const TERMINAL_SPECS: &[ModelSpec] = &[
    item("std::alloc::alloc", ALLOC),
    item("std::sys::alloc::unix::alloc", ALLOC).on(Platform::Unix),
    item("std::sys::alloc::windows::alloc", ALLOC).on(Platform::Windows),
    item("std::alloc::alloc_zeroed", ALLOC_ZEROED),
    item("std::sys::alloc::unix::alloc_zeroed", ALLOC_ZEROED).on(Platform::Unix),
    item("std::sys::alloc::windows::alloc_zeroed", ALLOC_ZEROED).on(Platform::Windows),
    item("std::alloc::realloc", REALLOC),
    item("std::sys::alloc::unix::realloc", REALLOC).on(Platform::Unix),
    item("std::sys::alloc::windows::realloc", REALLOC).on(Platform::Windows),
    item("std::alloc::dealloc", DEALLOC),
    item("std::sys::alloc::unix::dealloc", DEALLOC).on(Platform::Unix),
    item("std::sys::alloc::windows::dealloc", DEALLOC).on(Platform::Windows),
    item("alloc::alloc::box_free", BOX_FREE),
    item("alloc::alloc::exchange_malloc", EXCHANGE_MALLOC),
    item("std::alloc::Allocator::allocate", ALLOCATOR_ALLOCATE),
    impl_of(
        "std::alloc::Allocator",
        "allocate",
        Adt("std::alloc::Global"),
        ALLOCATOR_ALLOCATE,
    ),
    item(
        "allocator_api2::alloc::Allocator::allocate",
        ALLOCATOR_ALLOCATE,
    ),
    impl_of(
        "allocator_api2::alloc::Allocator",
        "allocate",
        Adt("allocator_api2::alloc::Global"),
        ALLOCATOR_ALLOCATE,
    ),
    item("std::alloc::Allocator::allocate_zeroed", ALLOCATOR_ALLOCATE),
    impl_of(
        "std::alloc::Allocator",
        "allocate_zeroed",
        Adt("std::alloc::Global"),
        ALLOCATOR_ALLOCATE,
    ),
    item(
        "allocator_api2::alloc::Allocator::allocate_zeroed",
        ALLOCATOR_ALLOCATE,
    ),
    impl_of(
        "allocator_api2::alloc::Allocator",
        "allocate_zeroed",
        Adt("allocator_api2::alloc::Global"),
        ALLOCATOR_ALLOCATE,
    ),
    item("std::alloc::Allocator::grow", ALLOCATOR_REALLOCATE),
    impl_of(
        "std::alloc::Allocator",
        "grow",
        Adt("std::alloc::Global"),
        ALLOCATOR_REALLOCATE,
    ),
    item(
        "allocator_api2::alloc::Allocator::grow",
        ALLOCATOR_REALLOCATE,
    ),
    impl_of(
        "allocator_api2::alloc::Allocator",
        "grow",
        Adt("allocator_api2::alloc::Global"),
        ALLOCATOR_REALLOCATE,
    ),
    item("std::alloc::Allocator::grow_zeroed", ALLOCATOR_REALLOCATE),
    impl_of(
        "std::alloc::Allocator",
        "grow_zeroed",
        Adt("std::alloc::Global"),
        ALLOCATOR_REALLOCATE,
    ),
    item(
        "allocator_api2::alloc::Allocator::grow_zeroed",
        ALLOCATOR_REALLOCATE,
    ),
    impl_of(
        "allocator_api2::alloc::Allocator",
        "grow_zeroed",
        Adt("allocator_api2::alloc::Global"),
        ALLOCATOR_REALLOCATE,
    ),
    item("std::alloc::Allocator::shrink", ALLOCATOR_REALLOCATE),
    impl_of(
        "std::alloc::Allocator",
        "shrink",
        Adt("std::alloc::Global"),
        ALLOCATOR_REALLOCATE,
    ),
    item(
        "allocator_api2::alloc::Allocator::shrink",
        ALLOCATOR_REALLOCATE,
    ),
    impl_of(
        "allocator_api2::alloc::Allocator",
        "shrink",
        Adt("allocator_api2::alloc::Global"),
        ALLOCATOR_REALLOCATE,
    ),
    item("std::alloc::Allocator::deallocate", ALLOCATOR_DEALLOCATE),
    impl_of(
        "std::alloc::Allocator",
        "deallocate",
        Adt("std::alloc::Global"),
        ALLOCATOR_DEALLOCATE,
    ),
    item(
        "allocator_api2::alloc::Allocator::deallocate",
        ALLOCATOR_DEALLOCATE,
    ),
    impl_of(
        "allocator_api2::alloc::Allocator",
        "deallocate",
        Adt("allocator_api2::alloc::Global"),
        ALLOCATOR_DEALLOCATE,
    ),
    item("std::alloc::Global::alloc_impl", ALLOCATOR_ALLOCATE),
    item("std::alloc::Global::alloc_impl_runtime", ALLOCATOR_ALLOCATE),
    item("std::alloc::Global::grow_impl", ALLOCATOR_REALLOCATE),
    item(
        "std::alloc::Global::grow_impl_runtime",
        ALLOCATOR_REALLOCATE,
    ),
    item("std::alloc::Global::shrink_impl", ALLOCATOR_REALLOCATE),
    item(
        "std::alloc::Global::shrink_impl_runtime",
        ALLOCATOR_REALLOCATE,
    ),
    item("std::alloc::Global::deallocate_impl", ALLOCATOR_DEALLOCATE),
    item(
        "std::alloc::Global::deallocate_impl_runtime",
        ALLOCATOR_DEALLOCATE,
    ),
    item("std::alloc::GlobalAlloc::alloc", GLOBAL_ALLOC_ALLOCATE),
    impl_of(
        "std::alloc::GlobalAlloc",
        "alloc",
        Adt("std::alloc::System"),
        GLOBAL_ALLOC_ALLOCATE,
    ),
    item(
        "std::alloc::GlobalAlloc::alloc_zeroed",
        GLOBAL_ALLOC_ALLOCATE,
    ),
    impl_of(
        "std::alloc::GlobalAlloc",
        "alloc_zeroed",
        Adt("std::alloc::System"),
        GLOBAL_ALLOC_ALLOCATE,
    ),
    item("std::alloc::GlobalAlloc::realloc", GLOBAL_ALLOC_REALLOCATE),
    impl_of(
        "std::alloc::GlobalAlloc",
        "realloc",
        Adt("std::alloc::System"),
        GLOBAL_ALLOC_REALLOCATE,
    ),
    item("std::alloc::GlobalAlloc::dealloc", GLOBAL_ALLOC_DEALLOCATE),
    impl_of(
        "std::alloc::GlobalAlloc",
        "dealloc",
        Adt("std::alloc::System"),
        GLOBAL_ALLOC_DEALLOCATE,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "libc",
            name: "malloc",
        },
        LIBC_MALLOC,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "libc",
            name: "calloc",
        },
        LIBC_CALLOC,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "libc",
            name: "aligned_alloc",
        },
        LIBC_ALIGNED_ALLOC,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "libc",
            name: "posix_memalign",
        },
        LIBC_POSIX_MEMALIGN,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "libc",
            name: "realloc",
        },
        LIBC_REALLOC,
    ),
    ModelSpec::new(
        ModelTarget::Foreign {
            krate: "libc",
            name: "free",
        },
        LIBC_FREE,
    ),
    ModelSpec::new(ModelTarget::LinkSymbol("__rust_alloc"), RUST_ALLOC),
    ModelSpec::new(ModelTarget::LinkSymbol("__rdl_alloc"), RUST_ALLOC),
    item("alloc::alloc::__rust_alloc", RUST_ALLOC),
    item(
        "std::alloc::__default_lib_allocator::__rdl_alloc",
        RUST_ALLOC,
    ),
    ModelSpec::new(
        ModelTarget::LinkSymbol("__rust_alloc_zeroed"),
        RUST_ALLOC_ZEROED,
    ),
    ModelSpec::new(
        ModelTarget::LinkSymbol("__rdl_alloc_zeroed"),
        RUST_ALLOC_ZEROED,
    ),
    item("alloc::alloc::__rust_alloc_zeroed", RUST_ALLOC_ZEROED),
    item(
        "std::alloc::__default_lib_allocator::__rdl_alloc_zeroed",
        RUST_ALLOC_ZEROED,
    ),
    ModelSpec::new(ModelTarget::LinkSymbol("__rust_realloc"), RUST_REALLOC),
    ModelSpec::new(ModelTarget::LinkSymbol("__rdl_realloc"), RUST_REALLOC),
    item("alloc::alloc::__rust_realloc", RUST_REALLOC),
    item(
        "std::alloc::__default_lib_allocator::__rdl_realloc",
        RUST_REALLOC,
    ),
    ModelSpec::new(ModelTarget::LinkSymbol("__rust_dealloc"), RUST_DEALLOC),
    ModelSpec::new(ModelTarget::LinkSymbol("__rdl_dealloc"), RUST_DEALLOC),
    item("alloc::alloc::__rust_dealloc", RUST_DEALLOC),
    item(
        "std::alloc::__default_lib_allocator::__rdl_dealloc",
        RUST_DEALLOC,
    ),
];
