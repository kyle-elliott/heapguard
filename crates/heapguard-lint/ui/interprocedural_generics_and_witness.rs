//! Allocations through generic callees, and their witnesses.
#![expect(dead_code, reason = "the fixture keeps items that only the analysis reads")]
use std::sync::Arc;

#[derive(Clone)]
struct Operand(u64);

fn duplicate<T: Clone>(x: &T) -> T {
    x.clone()
}

fn call_duplicate_u64(x: &u64) -> u64 {
    // Allocation-free!
    duplicate(x)
}

fn call_duplicate_arc(x: &Arc<u64>) -> Arc<u64> {
    // Allocation-free!
    duplicate(x)
}

fn call_duplicate_string(x: &String) -> String {
    // Transitive allocation through duplicate::<String> -> String::clone!
    duplicate(x)
}

fn call_duplicate_box(x: &Box<u64>) -> Box<u64> {
    // Transitive allocation through duplicate::<Box<u64>> -> Box::<u64>::clone!
    duplicate(x)
}

fn decode_operands(out: &mut Vec<Operand>) {
    out.push(Operand(1));
}

fn decode_instruction(out: &mut Vec<Operand>) {
    decode_operands(out);
}

fn main() {
    let _ = call_duplicate_u64(&42);
    let a = Arc::new(7u64);
    let _ = call_duplicate_arc(&a);
    let s = String::new();
    let _ = call_duplicate_string(&s);
    let b = Box::new(9u64);
    let _ = call_duplicate_box(&b);
    let mut ops = Vec::new();
    decode_instruction(&mut ops);
}
