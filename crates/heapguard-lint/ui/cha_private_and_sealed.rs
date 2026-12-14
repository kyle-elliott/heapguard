//! Class hierarchy analysis of private and sealed traits behind `dyn` calls.
#![expect(dead_code, reason = "the fixture keeps items that only the analysis reads")]
// 1. Private trait with only allocation-free impls -> Layer 3A proves `&dyn PureEngine` free!
trait PureEngine {
    fn step(&self, x: u64) -> u64;
}

struct EngineA;
struct EngineB;

impl PureEngine for EngineA {
    fn step(&self, x: u64) -> u64 {
        x.wrapping_add(1)
    }
}

impl PureEngine for EngineB {
    fn step(&self, x: u64) -> u64 {
        x.wrapping_mul(2)
    }
}

fn call_pure_engine(e: &dyn PureEngine, x: u64) -> u64 {
    e.step(x)
}

// 2. Private trait with 1 pure + 1 allocating impl -> Layer 3A catches transitive allocation!
trait MixedEngine {
    fn run(&self, x: u64) -> u64;
}

struct PureImpl;
struct AllocImpl;

impl MixedEngine for PureImpl {
    fn run(&self, x: u64) -> u64 {
        x + 1
    }
}

impl MixedEngine for AllocImpl {
    fn run(&self, x: u64) -> u64 {
        let b = Box::new(x);
        *b
    }
}

fn call_mixed_engine(e: &dyn MixedEngine, x: u64) -> u64 {
    e.run(x)
}

// 3. Sealed `pub trait` with an inherited default method -> Layer 3A resolves!
mod sealed {
    pub trait Sealed {}
}

pub trait SealedPure: sealed::Sealed {
    fn base(&self) -> u64;
    fn derived(&self) -> u64 {
        self.base().wrapping_add(10)
    }
}

pub struct SealedStruct(u64);
impl sealed::Sealed for SealedStruct {}
impl SealedPure for SealedStruct {
    fn base(&self) -> u64 {
        self.0
    }
}

pub fn call_sealed_default(s: &dyn SealedPure) -> u64 {
    s.derived()
}

// 4. Trait with an open blanket impl (`impl<T> Trait for T`) -> Layer 3A conservatively stays Unknown!
trait OpenBlanket {
    fn ping(&self) -> u64;
}

impl<T> OpenBlanket for T {
    fn ping(&self) -> u64 {
        1
    }
}

fn call_blanket(b: &dyn OpenBlanket) -> u64 {
    b.ping()
}

// 5. Regression (zerocopy-0.8.66): unsized DST `Self` (`str`) on a trait with a
// `where Self: Sized` default method referencing `MaybeUninit<Self>` must NOT ICE
// during CHA default-method discovery!
trait UnsizedDefault {
    fn tag(&self) -> usize;
    fn maybe_uninit_helper() -> usize
    where
        Self: Sized,
    {
        core::mem::size_of::<core::mem::MaybeUninit<Self>>()
    }
}

impl UnsizedDefault for str {
    fn tag(&self) -> usize {
        self.len()
    }
}

impl UnsizedDefault for u64 {
    fn tag(&self) -> usize {
        *self as usize
    }
}

fn call_unsized_default(u: &dyn UnsizedDefault) -> usize {
    u.tag()
}

// 6. The default method that a forwarding impl inherits runs the trait's default body with
// `Self = &T`, which allocates, so the `&dyn` call of that method allocates although the one
// concrete impl overrides it allocation-free.
trait Delegated {
    fn value(&self) -> u64;
    fn provided(&self) -> u64 {
        let b = Box::new(self.value());
        *b
    }
}

struct DelegatedImpl;

impl Delegated for DelegatedImpl {
    fn value(&self) -> u64 {
        1
    }
    fn provided(&self) -> u64 {
        2
    }
}

impl<T: Delegated + ?Sized> Delegated for &T {
    fn value(&self) -> u64 {
        (**self).value()
    }
}

fn call_delegated_default(d: &dyn Delegated) -> u64 {
    d.provided()
}

// 7. An override of a forwarding impl runs its own body: the override of `&T` allocates before it
// forwards, so the `&dyn` call allocates although the one concrete impl does not.
trait Forwarded {
    fn get(&self) -> u64;
}

struct ForwardedImpl;

impl Forwarded for ForwardedImpl {
    fn get(&self) -> u64 {
        3
    }
}

impl<T: Forwarded + ?Sized> Forwarded for &T {
    fn get(&self) -> u64 {
        let b = Box::new((**self).get());
        *b
    }
}

fn call_forwarded(f: &dyn Forwarded) -> u64 {
    f.get()
}

fn main() {
    let a = EngineA;
    let b = EngineB;
    let _ = call_pure_engine(&a, 1);
    let _ = call_pure_engine(&b, 2);

    let p = PureImpl;
    let al = AllocImpl;
    let _ = call_mixed_engine(&p, 3);
    let _ = call_mixed_engine(&al, 4);

    let ss = SealedStruct(5);
    let _ = call_sealed_default(&ss);

    let _ = call_blanket(&42u64);
    let _ = call_unsized_default(&7u64);
    let _ = "hello".tag();

    let di = DelegatedImpl;
    let _ = call_delegated_default(&di);
    let _ = call_delegated_default(&&di);

    let fi = ForwardedImpl;
    let _ = call_forwarded(&fi);
    let _ = call_forwarded(&&fi);
}
