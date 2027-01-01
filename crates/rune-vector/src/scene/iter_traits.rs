//! Explicit-stack iterative `Drop`, `Clone`, `PartialEq`, and `Debug` for [`VectorGroup`] and
//! [`VectorNode`] so arbitrarily deep trees cannot overflow the call stack.

use std::fmt;
use std::slice::Iter;

use super::{VectorGroup, VectorNode};

fn clone_group_shell(g: &VectorGroup) -> VectorGroup {
    VectorGroup {
        name: g.name.clone(),
        transform: g.transform.clone(),
        opacity: g.opacity.clone(),
        visible: g.visible,
        time_range: g.time_range,
        clip: g.clip.clone(),
        matte: g.matte.clone(),
        children: Vec::with_capacity(g.children.len()),
        ext: g.ext.clone(),
    }
}

impl Drop for VectorGroup {
    fn drop(&mut self) {
        if self.children.is_empty() {
            return;
        }
        let mut stack = Vec::new();
        for child in self.children.drain(..) {
            if let VectorNode::Group(g) = child
                && !g.children.is_empty()
            {
                stack.push(g);
            }
        }
        while let Some(mut group) = stack.pop() {
            for child in group.children.drain(..) {
                if let VectorNode::Group(g) = child
                    && !g.children.is_empty()
                {
                    stack.push(g);
                }
            }
        }
    }
}

impl Clone for VectorGroup {
    fn clone(&self) -> Self {
        let mut stack = vec![(clone_group_shell(self), self.children.iter())];
        loop {
            let next = stack.last_mut().and_then(|(_, it)| it.next());
            match next {
                Some(VectorNode::Shape(s)) => {
                    if let Some((parent, _)) = stack.last_mut() {
                        parent.children.push(VectorNode::Shape(s.clone()));
                    }
                }
                Some(VectorNode::Group(g)) => {
                    stack.push((clone_group_shell(g), g.children.iter()));
                }
                None => {
                    let Some((done, _)) = stack.pop() else {
                        return VectorGroup::new();
                    };
                    if let Some((parent, _)) = stack.last_mut() {
                        parent.children.push(VectorNode::Group(done));
                    } else {
                        return done;
                    }
                }
            }
        }
    }
}

impl Clone for VectorNode {
    fn clone(&self) -> Self {
        match self {
            Self::Group(g) => Self::Group(g.clone()),
            Self::Shape(s) => Self::Shape(s.clone()),
        }
    }
}

impl PartialEq for VectorGroup {
    fn eq(&self, other: &Self) -> bool {
        let mut stack = vec![(self, other)];
        while let Some((a, b)) = stack.pop() {
            if a.name != b.name
                || a.transform != b.transform
                || a.opacity != b.opacity
                || a.visible != b.visible
                || a.time_range != b.time_range
                || a.clip != b.clip
                || a.matte != b.matte
                || a.ext != b.ext
                || a.children.len() != b.children.len()
            {
                return false;
            }
            for (ca, cb) in a.children.iter().zip(&b.children) {
                match (ca, cb) {
                    (VectorNode::Group(ga), VectorNode::Group(gb)) => stack.push((ga, gb)),
                    (VectorNode::Shape(sa), VectorNode::Shape(sb)) => {
                        if sa != sb {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }
        }
        true
    }
}

impl PartialEq for VectorNode {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Group(a), Self::Group(b)) => a == b,
            (Self::Shape(a), Self::Shape(b)) => a == b,
            _ => false,
        }
    }
}

enum DebugStep<'a> {
    Group(&'a VectorGroup),
    Node(&'a VectorNode),
    Children { iter: Iter<'a, VectorNode>, first: bool },
    Close(&'static str),
}

fn fmt_steps(initial: DebugStep<'_>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let mut stack = vec![initial];
    while let Some(step) = stack.pop() {
        match step {
            DebugStep::Close(s) => f.write_str(s)?,
            DebugStep::Node(VectorNode::Shape(s)) => write!(f, "Shape({s:?})")?,
            DebugStep::Node(VectorNode::Group(g)) => {
                f.write_str("Group(")?;
                stack.push(DebugStep::Close(")"));
                stack.push(DebugStep::Group(g));
            }
            DebugStep::Group(g) => {
                write!(
                    f,
                    "VectorGroup {{ name: {:?}, transform: {:?}, opacity: {:?}, visible: {:?}, time_range: {:?}, clip: {:?}, matte: {:?}, children: [",
                    g.name, g.transform, g.opacity, g.visible, g.time_range, g.clip, g.matte,
                )?;
                stack.push(DebugStep::Children { iter: g.children.iter(), first: true });
            }
            DebugStep::Children { mut iter, first } => {
                if let Some(child) = iter.next() {
                    if !first {
                        f.write_str(", ")?;
                    }
                    stack.push(DebugStep::Children { iter, first: false });
                    stack.push(DebugStep::Node(child));
                } else {
                    f.write_str("] }")?;
                }
            }
        }
    }
    Ok(())
}

impl fmt::Debug for VectorGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_steps(DebugStep::Group(self), f)
    }
}

impl fmt::Debug for VectorNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_steps(DebugStep::Node(self), f)
    }
}
