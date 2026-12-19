//! A field that only its crate can write holds the functions that the crate writes into it: also
//! those that `mem::replace` writes through `&mut self.cb`, so a call through the field is unknown
//! when a borrow of it lets other code write it. A field of a type parameter (`f: P`), which a
//! generic body writes with values that the crate does not see, resolves through what the value
//! that holds it carries, not through the writes of the crate.

fn inc(x: u64) -> u64 {
    x.wrapping_add(1)
}

fn boxed_inc(x: u64) -> u64 {
    *Box::new(x) + 1
}

struct Holder {
    cb: fn(u64) -> u64,
}

impl Holder {
    fn swap_in(&mut self, f: fn(u64) -> u64) -> fn(u64) -> u64 {
        std::mem::replace(&mut self.cb, f)
    }

    fn call(&self) -> u64 {
        (self.cb)(1)
    }
}

struct Fixed {
    cb: fn(u64) -> u64,
}

impl Fixed {
    /// @heapguard:alloc_free
    fn call(&self) -> u64 {
        (self.cb)(1)
    }
}

struct Gen<P> {
    f: P,
}

impl<P: Fn(u64) -> u64> Gen<P> {
    fn set(&mut self, f: P) {
        self.f = f;
    }

    fn call(&self) -> u64 {
        (self.f)(1)
    }
}

fn main() {
    let mut holder = Holder { cb: inc };
    let _ = holder.swap_in(boxed_inc);
    let _ = holder.call();
    let fixed = Fixed { cb: inc };
    let _ = fixed.call();
    let mut generic = Gen {
        f: inc as fn(u64) -> u64,
    };
    generic.set(boxed_inc);
    let _ = generic.call();
}
