use super::Node;
use crate::El;

/// Every builder call moves an `El`, and flatten moves each into a `Node`, so their sizes are
/// paid per element per rebuild. Fields most elements leave unset live behind a pointer.
#[test]
fn elements_and_nodes_stay_small() {
    let (el, node) = (std::mem::size_of::<El>(), std::mem::size_of::<Node>());
    eprintln!(
        "SIZES El={el} Node={node} NodeCold={} NodeRare={} TextSpec={} TextCold={} TextStyle={} TextDir={} Visual={} CompactStyle={} PaintRec={}",
        std::mem::size_of::<super::types::NodeCold>(),
        std::mem::size_of::<super::types::NodeRare>(),
        std::mem::size_of::<crate::el::TextSpec>(),
        std::mem::size_of::<crate::el::TextCold>(),
        std::mem::size_of::<crate::TextStyle>(),
        std::mem::size_of::<crate::text::TextDir>(),
        std::mem::size_of::<crate::el::Visual>(),
        std::mem::size_of::<rune_taffy::CompactStyle>(),
        std::mem::size_of::<super::paint::keep::PaintRec>(),
    );
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(el, 192, "El must stay 192 bytes");
        assert_eq!(node, 192, "Node must stay packed at 192 bytes (3 cache lines)");
        assert!(std::mem::size_of::<super::types::NodeCold>() <= 160, "NodeCold must stay compact (<= 160 bytes)");
        assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 112, "TextSpec must stay packed at 112 bytes");
        assert!(std::mem::size_of::<super::paint::keep::PaintRec>() <= 64, "PaintRec must stay packed to <= 64 bytes");
    }
    assert!(el <= 192 && node <= 192, "El is {el} bytes and Node {node}");
}
