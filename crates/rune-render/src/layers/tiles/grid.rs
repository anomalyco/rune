//! Tile coordinate packing, visible tile grid intersection, and tile residency checks.

pub use rune_paint::subtree_capture::{
    ResidentTileEntry, TileGrid, TileKey, TilePlacement, all_visible_tiles_resident,
    can_tile_cache_bounds, pack_tile_coord, tiled_cache_resident,
};
