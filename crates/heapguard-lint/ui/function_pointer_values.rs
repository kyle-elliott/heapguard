//! Function pointers whose value the analysis sees (kyle-elliott/heapguard#91): a local that holds
//! a function item, through the generic functions that take it by value or by `&mut` (`Filter`
//! passes `&mut self.predicate` to `find`), a field of the promoted table that a generic function
//! returns (`&'static Vtable`), and a method of a type parameter whose trait the crate closes. A
//! pointer whose value the analysis does not see stays unknown (a `Waker` of a caller), and so does
//! one that a generic function may overwrite with a value that it gets elsewhere: from another
//! argument, a bound that makes one, a trait object that makes one, or a `dyn Any` downcast.

use std::any::Any;
use std::ptr::NonNull;
use std::task::Waker;

fn is_even(x: &&u32) -> bool {
    **x % 2 == 0
}

fn is_boxed_even(x: &&u32) -> bool {
    *Box::new(**x) % 2 == 0
}

/// @heapguard:alloc_free
fn count_even(v: &[u32]) -> usize {
    let pred: fn(&&u32) -> bool = is_even;
    v.iter().filter(pred).count()
}

/// @heapguard:alloc_free
fn sum_even(v: &[u32]) -> u32 {
    let pred: fn(&&u32) -> bool = is_even;
    let mut total = 0;
    for x in v.iter().filter(pred) {
        total += *x;
    }
    total
}

fn first_boxed_even(v: &[u32]) -> Option<&u32> {
    let pred: fn(&&u32) -> bool = is_boxed_even;
    v.iter().filter(pred).next()
}

fn clone_waker(w: &Waker) -> Waker {
    w.clone()
}

fn inc(x: u64) -> u64 {
    x.wrapping_add(1)
}

fn boxed_inc(x: u64) -> u64 {
    *Box::new(x) + 1
}

fn apply_twice<F: FnMut(u64) -> u64>(f: &mut F, x: u64) -> u64 {
    let y = f(x);
    f(y)
}

/// @heapguard:alloc_free
fn twice_inc() -> u64 {
    let mut f: fn(u64) -> u64 = inc;
    apply_twice(&mut f, 1)
}

fn overwrite<P>(slot: &mut P, with: P) {
    *slot = with;
}

trait Make {
    fn make() -> Self;
}

impl Make for fn(u64) -> u64 {
    fn make() -> Self {
        boxed_inc
    }
}

fn remake<P: Make>(slot: &mut P) {
    *slot = P::make();
}

trait MakeFrom<P> {
    fn make(&self) -> P;
}

struct Maker;

impl MakeFrom<fn(u64) -> u64> for Maker {
    fn make(&self) -> fn(u64) -> u64 {
        boxed_inc
    }
}

fn refill<P>(slot: &mut (P, &dyn MakeFrom<P>)) {
    slot.0 = slot.1.make();
}

fn downcast<P: 'static>(slot: &mut P) {
    if let Some(f) = (slot as &mut dyn Any).downcast_mut::<fn(u64) -> u64>() {
        *f = boxed_inc;
    }
}

fn overwritten() -> u64 {
    let mut f: fn(u64) -> u64 = inc;
    overwrite(&mut f, boxed_inc);
    f(1)
}

fn remade() -> u64 {
    let mut f: fn(u64) -> u64 = inc;
    remake(&mut f);
    f(1)
}

fn refilled() -> u64 {
    let mut slot: (fn(u64) -> u64, &dyn MakeFrom<fn(u64) -> u64>) = (inc, &Maker);
    refill(&mut slot);
    (slot.0)(1)
}

fn downcasted() -> u64 {
    let mut f: fn(u64) -> u64 = inc;
    downcast(&mut f);
    f(1)
}

struct Vtable {
    poll: unsafe fn(NonNull<Header>),
    dealloc: unsafe fn(NonNull<Header>),
}

struct Header {
    vtable: &'static Vtable,
}

struct Cell<T> {
    header: Header,
    value: T,
}

fn vtable<T>() -> &'static Vtable {
    &Vtable {
        poll: poll::<T>,
        dealloc: dealloc::<T>,
    }
}

unsafe fn poll<T>(_ptr: NonNull<Header>) {}

unsafe fn dealloc<T>(ptr: NonNull<Header>) {
    drop(unsafe { Box::from_raw(ptr.cast::<Cell<T>>().as_ptr()) });
}

struct RawTask {
    ptr: NonNull<Header>,
}

impl RawTask {
    fn new<T>(value: T) -> RawTask {
        let cell = Box::new(Cell {
            header: Header {
                vtable: vtable::<T>(),
            },
            value,
        });
        // `dealloc` frees the cell.
        RawTask {
            ptr: unsafe { NonNull::new_unchecked(Box::into_raw(cell)) }.cast(),
        }
    }

    /// @heapguard:alloc_free
    fn poll(&self) {
        unsafe { (self.ptr.as_ref().vtable.poll)(self.ptr) }
    }

    /// The drop of `T` is a condition of `dealloc::<T>`, which the pointer reaches without `T`.
    fn dealloc(self) {
        unsafe { (self.ptr.as_ref().vtable.dealloc)(self.ptr) }
    }
}

trait Job {
    unsafe fn execute(this: *const ());
}

struct JobRef {
    pointer: *const (),
    execute_fn: unsafe fn(*const ()),
}

impl JobRef {
    fn new<T: Job>(data: *const T) -> JobRef {
        JobRef {
            pointer: data.cast(),
            execute_fn: <T as Job>::execute,
        }
    }

    /// @heapguard:alloc_free
    fn execute(self) {
        unsafe { (self.execute_fn)(self.pointer) }
    }
}

struct Ping;

impl Job for Ping {
    unsafe fn execute(_this: *const ()) {}
}

struct Pong(u32);

impl Job for Pong {
    unsafe fn execute(this: *const ()) {
        let _ = unsafe { (*this.cast::<Pong>()).0 };
    }
}

fn main() {
    let v = [1, 2, 3];
    let _ = count_even(&v);
    let _ = sum_even(&v);
    let _ = first_boxed_even(&v);
    let _ = twice_inc();
    let _ = overwritten();
    let _ = remade();
    let _ = refilled();
    let _ = downcasted();
    let task = RawTask::new(String::new());
    task.poll();
    task.dealloc();
    JobRef::new(&Ping).execute();
    JobRef::new(&Pong(1)).execute();
}
