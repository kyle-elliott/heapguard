//! kyle-elliott/heapguard#55: the witness of a recursive call has a frame for that call, so its
//! next frame names the call in the callee that allocates. A witness does not repeat a call: the
//! witness of a call that the callee's witness runs through again starts at that call.
#![crate_type = "lib"]

pub struct Stream {
    pub command: String,
    pub depth: u32,
}

/// The witness of the recursive call starts with two frames of `index`: the call, then the clone.
pub fn index(stream: &Stream) -> u64 {
    if stream.depth > 0 {
        let next = Stream {
            command: stream.command.clone(),
            depth: stream.depth - 1,
        };
        return index(&next);
    }
    stream.command.len() as u64
}

/// The witness of each call of the cycle names the other function, then the copy.
pub fn even(name: &str, depth: u32) -> usize {
    if depth == 0 {
        return name.len();
    }
    odd(name, depth - 1)
}

pub fn odd(name: &str, depth: u32) -> usize {
    let owned = name.to_owned();
    even(&owned, depth)
}

pub struct Node {
    pub value: u32,
    pub bad: bool,
    pub children: Vec<Node>,
}

/// The allocation runs only for the `Err` return, so the hot unknown call explains the recursive
/// call: the witness of the recursive call is the one of the function, which runs through it.
pub fn walk(node: &Node, visit: &dyn Fn(u32)) -> Result<(), String> {
    visit(node.value);
    if node.bad {
        return Err(format!("bad {}", node.value));
    }
    for child in &node.children {
        walk(child, visit)?;
    }
    Ok(())
}

/// The same through a cycle of two functions.
pub fn walk_tree(node: &Node, visit: &dyn Fn(u32)) -> Result<(), String> {
    visit(node.value);
    walk_children(node, visit)
}

pub fn walk_children(node: &Node, visit: &dyn Fn(u32)) -> Result<(), String> {
    if node.bad {
        return Err(format!("bad {}", node.value));
    }
    for child in &node.children {
        walk_tree(child, visit)?;
    }
    Ok(())
}
