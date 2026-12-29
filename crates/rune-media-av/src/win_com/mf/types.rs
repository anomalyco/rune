//! Media Foundation enums, flags, and POD structs with compile-time layout assertions.

use core::mem::{offset_of, size_of};
use rune_win32::Win32::Foundation::SIZE;

media_enum!(pub(crate) struct MF_FILE_ACCESSMODE(pub i32););
pub(crate) const MF_ACCESSMODE_READ: MF_FILE_ACCESSMODE = MF_FILE_ACCESSMODE(1);

media_enum!(pub(crate) struct MF_FILE_OPENMODE(pub i32););
pub(crate) const MF_OPENMODE_FAIL_IF_NOT_EXIST: MF_FILE_OPENMODE = MF_FILE_OPENMODE(0);

media_enum!(pub(crate) struct MF_FILE_FLAGS(pub i32););
pub(crate) const MF_FILEFLAGS_NONE: MF_FILE_FLAGS = MF_FILE_FLAGS(0);

media_enum!(pub(crate) struct MF_OBJECT_TYPE(pub i32););
pub(crate) const MF_OBJECT_INVALID: MF_OBJECT_TYPE = MF_OBJECT_TYPE(2);

media_flags!(pub(crate) struct MF_RESOLUTION_FLAGS(pub i32););
pub(crate) const MF_RESOLUTION_MEDIASOURCE: MF_RESOLUTION_FLAGS = MF_RESOLUTION_FLAGS(1);
pub(crate) const MF_RESOLUTION_CONTENT_DOES_NOT_HAVE_TO_MATCH_EXTENSION_OR_MIME_TYPE:
    MF_RESOLUTION_FLAGS = MF_RESOLUTION_FLAGS(16);
pub(crate) const MF_RESOLUTION_DISABLE_LOCAL_PLUGINS: MF_RESOLUTION_FLAGS = MF_RESOLUTION_FLAGS(64);
pub(crate) const MF_RESOLUTION_READ: MF_RESOLUTION_FLAGS = MF_RESOLUTION_FLAGS(65536);

media_enum!(pub(crate) struct MF_SOURCE_READER_CONSTANTS(pub i32););
pub(crate) const MF_SOURCE_READER_MEDIASOURCE: MF_SOURCE_READER_CONSTANTS =
    MF_SOURCE_READER_CONSTANTS(-1);
pub(crate) const MF_SOURCE_READER_ALL_STREAMS: MF_SOURCE_READER_CONSTANTS =
    MF_SOURCE_READER_CONSTANTS(-2);
pub(crate) const MF_SOURCE_READER_ANY_STREAM: MF_SOURCE_READER_CONSTANTS =
    MF_SOURCE_READER_CONSTANTS(-2);
pub(crate) const MF_SOURCE_READER_FIRST_VIDEO_STREAM: MF_SOURCE_READER_CONSTANTS =
    MF_SOURCE_READER_CONSTANTS(-4);

media_enum!(pub(crate) struct MF_SOURCE_READER_FLAG(pub i32););
pub(crate) const MF_SOURCE_READERF_ERROR: MF_SOURCE_READER_FLAG = MF_SOURCE_READER_FLAG(1);
pub(crate) const MF_SOURCE_READERF_ENDOFSTREAM: MF_SOURCE_READER_FLAG = MF_SOURCE_READER_FLAG(2);
pub(crate) const MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED: MF_SOURCE_READER_FLAG =
    MF_SOURCE_READER_FLAG(0x10);
pub(crate) const MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED: MF_SOURCE_READER_FLAG =
    MF_SOURCE_READER_FLAG(0x20);
pub(crate) const MF_SOURCE_READERF_STREAMTICK: MF_SOURCE_READER_FLAG = MF_SOURCE_READER_FLAG(0x100);

media_enum!(pub(crate) struct MF2DBuffer_LockFlags(pub i32););
pub(crate) const MF2DBuffer_LockFlags_Read: MF2DBuffer_LockFlags = MF2DBuffer_LockFlags(1);

media_enum!(pub(crate) struct MFNominalRange(pub i32););
pub(crate) const MFNominalRange_0_255: MFNominalRange = MFNominalRange(1);

media_enum!(pub(crate) struct MFVideoTransferMatrix(pub i32););
pub(crate) const MFVideoTransferMatrix_BT709: MFVideoTransferMatrix = MFVideoTransferMatrix(1);
pub(crate) const MFVideoTransferMatrix_BT601: MFVideoTransferMatrix = MFVideoTransferMatrix(2);
pub(crate) const MFVideoTransferMatrix_BT2020_10: MFVideoTransferMatrix = MFVideoTransferMatrix(4);
pub(crate) const MFVideoTransferMatrix_BT2020_12: MFVideoTransferMatrix = MFVideoTransferMatrix(5);

media_enum!(pub(crate) struct MFVideoTransferFunction(pub i32););
pub(crate) const MFVideoTransFunc_2084: MFVideoTransferFunction = MFVideoTransferFunction(15);
pub(crate) const MFVideoTransFunc_HLG: MFVideoTransferFunction = MFVideoTransferFunction(16);

media_enum!(pub(crate) struct MFVideoPrimaries(pub i32););
pub(crate) const MFVideoPrimaries_BT709: MFVideoPrimaries = MFVideoPrimaries(2);
pub(crate) const MFVideoPrimaries_BT2020: MFVideoPrimaries = MFVideoPrimaries(9);
pub(crate) const MFVideoPrimaries_DCI_P3: MFVideoPrimaries = MFVideoPrimaries(11);
pub(crate) const MFVideoPrimaries_Display_P3: MFVideoPrimaries = MFVideoPrimaries(13);

media_enum!(pub(crate) struct MFBYTESTREAM_SEEK_ORIGIN(pub i32););

pub(crate) const MFBYTESTREAM_IS_READABLE: u32 = 1;
pub(crate) const MFBYTESTREAM_IS_SEEKABLE: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct MFOffset {
    pub fract: u16,
    pub value: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct MFVideoArea {
    pub OffsetX: MFOffset,
    pub OffsetY: MFOffset,
    pub Area: SIZE,
}

const _: () = {
    assert!(size_of::<MFOffset>() == 4);
    assert!(offset_of!(MFOffset, value) == 2);
    assert!(size_of::<MFVideoArea>() == 16);
    assert!(offset_of!(MFVideoArea, OffsetY) == 4);
    assert!(offset_of!(MFVideoArea, Area) == 8);
};
