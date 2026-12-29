//! Media Foundation attribute, media-type, format, category, and codec API GUID constants.

use crate::win_com::Guid;

pub(crate) const MF_MT_MAJOR_TYPE: Guid =
    Guid::from_u128(0x48eba18e_f8c9_4687_bf11_0a74c9f96a8f);
pub(crate) const MF_MT_SUBTYPE: Guid =
    Guid::from_u128(0xf7e34c9a_42e8_4714_b74b_cb29d72c35e5);
pub(crate) const MF_MT_FRAME_SIZE: Guid =
    Guid::from_u128(0x1652c33d_d6b2_4012_b834_72030849a37d);
pub(crate) const MF_MT_FRAME_RATE: Guid =
    Guid::from_u128(0xc459a2e8_3d2c_4e44_b132_fee5156c7bb0);
pub(crate) const MF_MT_PIXEL_ASPECT_RATIO: Guid =
    Guid::from_u128(0xc6376a1e_8d0a_4027_be45_6d9a0ad39bb6);
pub(crate) const MF_MT_MINIMUM_DISPLAY_APERTURE: Guid =
    Guid::from_u128(0xd7388766_18fe_48c6_a177_ee894867c8c4);
pub(crate) const MF_MT_VIDEO_NOMINAL_RANGE: Guid =
    Guid::from_u128(0xc21b8ee5_b956_4071_8daf_325edf5cab11);
pub(crate) const MF_MT_YUV_MATRIX: Guid =
    Guid::from_u128(0x3e23d450_2c75_4d25_a00e_b91670d12327);
pub(crate) const MF_MT_VIDEO_ROTATION: Guid =
    Guid::from_u128(0xc380465d_2271_428c_9b83_ecea3b4a85c1);
pub(crate) const MF_MT_DEFAULT_STRIDE: Guid =
    Guid::from_u128(0x644b4e48_1e02_4516_b0eb_c01ca9d49ac6);
pub(crate) const MF_MT_AVG_BITRATE: Guid =
    Guid::from_u128(0x20332624_fb0d_4d9e_bd0d_cbf6786c102e);
pub(crate) const MF_MT_VIDEO_PROFILE: Guid =
    Guid::from_u128(0xad76a80b_2d5c_4e0b_b375_64e520137036);
pub(crate) const MF_MT_TRANSFER_FUNCTION: Guid =
    Guid::from_u128(0x5fb0fce9_be5c_4935_a811_ec838f8eed93);
pub(crate) const MF_MT_VIDEO_PRIMARIES: Guid =
    Guid::from_u128(0xdbfbe4d7_0740_4ee0_8192_850ab0e21935);
pub(crate) const MF_MT_MAX_LUMINANCE_LEVEL: Guid =
    Guid::from_u128(0x50253128_c110_4de4_98ae_46a324fae6da);
pub(crate) const MF_MT_MAX_FRAME_AVERAGE_LUMINANCE_LEVEL: Guid =
    Guid::from_u128(0x58d4bf57_6f52_4733_a195_a9e29ecf9e27);
pub(crate) const MF_MT_MAX_MASTERING_LUMINANCE: Guid =
    Guid::from_u128(0xd6c6b997_272f_4ca1_8d00_8042111a0ff6);
pub(crate) const MF_MT_MIN_MASTERING_LUMINANCE: Guid =
    Guid::from_u128(0x839a4460_4e7e_4b4f_ae79_cc08905c7b27);
pub(crate) const MF_MT_CUSTOM_VIDEO_PRIMARIES: Guid =
    Guid::from_u128(0x47537213_8cfb_4722_aa34_fbc9e24d77b8);
pub(crate) const MF_MT_AUDIO_CHANNEL_MASK: Guid =
    Guid::from_u128(0x55fb5765_644a_4caf_8479_938983bb1588);
pub(crate) const MF_MT_AUDIO_NUM_CHANNELS: Guid =
    Guid::from_u128(0x37e48bf5_645e_4c5b_89de_ada9e29b696a);
pub(crate) const MF_MT_AUDIO_SAMPLES_PER_SECOND: Guid =
    Guid::from_u128(0x5faeeae7_0290_4c31_9e8a_c534f68d9dba);
pub(crate) const MF_MT_AUDIO_AVG_BYTES_PER_SECOND: Guid =
    Guid::from_u128(0x1aab75c8_cfef_451c_ab95_ac034b8e1731);
pub(crate) const MF_MT_AUDIO_BLOCK_ALIGNMENT: Guid =
    Guid::from_u128(0x322de230_9eeb_43bd_ab7a_ff412251541d);
pub(crate) const MF_MT_AUDIO_BITS_PER_SAMPLE: Guid =
    Guid::from_u128(0xf2deb57f_40fa_4764_aa33_ed4f2d1ff669);
pub(crate) const MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION: Guid =
    Guid::from_u128(0x7632f0e6_9538_4d61_acda_ea29c8c14456);
pub(crate) const MF_MT_AAC_PAYLOAD_TYPE: Guid =
    Guid::from_u128(0xbfbabe79_7434_4d1c_94f0_72a3b9e17188);
pub(crate) const MF_PD_DURATION: Guid =
    Guid::from_u128(0x6c990d33_bb8e_477a_8598_0d5d96fcd88a);
pub(crate) const MF_SD_LANGUAGE: Guid =
    Guid::from_u128(0x00af2180_bdc2_423c_abca_f503593bc121);
pub(crate) const MF_SD_STREAM_NAME: Guid =
    Guid::from_u128(0x4f1b099d_d314_41e5_a781_7fefaa4c501f);
pub(crate) const MF_TRANSCODE_CONTAINERTYPE: Guid =
    Guid::from_u128(0x150ff23f_4abc_478b_ac4f_e1916fba1cca);
pub(crate) const MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN: Guid =
    Guid::from_u128(0x56b67165_219e_456d_a22e_2d3004c7fe56);
pub(crate) const MF_SOURCE_READER_D3D_MANAGER: Guid =
    Guid::from_u128(0xec822da2_e1e9_4b29_a0d8_563c719f5269);
pub(crate) const MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING: Guid =
    Guid::from_u128(0xfb394f3d_ccf1_42ee_bbb3_f9b845d5681d);
pub(crate) const MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING: Guid =
    Guid::from_u128(0x0f81da2c_b537_4672_a8b2_a681b17307a3);
pub(crate) const MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS: Guid =
    Guid::from_u128(0xa634a91c_822b_41b9_a494_4de4643612b0);
pub(crate) const MF_D3D12_SYNCHRONIZATION_OBJECT: Guid =
    Guid::from_u128(0x2a7c8d6a_85a6_494d_a046_06ea1a138f4b);
pub(crate) const MF_SA_D3D12_AWARE: Guid =
    Guid::from_u128(0x77f0bacb_17a8_4a50_9a7d_a5cc09d39d44);
pub(crate) const MFT_CATEGORY_VIDEO_DECODER: Guid =
    Guid::from_u128(0xd6c02d4b_6833_45b4_971a_05a4b04bab91);
pub(crate) const CODECAPI_AVDecNumWorkerThreads: Guid =
    Guid::from_u128(0x9561c3e8_ea9e_4435_9b1e_a93e691894d8);

pub(crate) const MFMediaType_Video: Guid =
    Guid::from_u128(0x73646976_0000_0010_8000_00aa00389b71);
pub(crate) const MFMediaType_Audio: Guid =
    Guid::from_u128(0x73647561_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_NV12: Guid =
    Guid::from_u128(0x3231564e_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_P010: Guid =
    Guid::from_u128(0x30313050_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_YUY2: Guid =
    Guid::from_u128(0x32595559_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_RGB32: Guid =
    Guid::from_u128(0x00000016_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_ARGB32: Guid =
    Guid::from_u128(0x00000015_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_H264: Guid =
    Guid::from_u128(0x34363248_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_HEVC: Guid =
    Guid::from_u128(0x43564548_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_HEVC_ES: Guid =
    Guid::from_u128(0x53564548_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_AV1: Guid =
    Guid::from_u128(0x31305641_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_VP90: Guid =
    Guid::from_u128(0x30395056_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_VP80: Guid =
    Guid::from_u128(0x30385056_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_MP4V: Guid =
    Guid::from_u128(0x5634504d_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_MJPG: Guid =
    Guid::from_u128(0x47504a4d_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_WMV3: Guid =
    Guid::from_u128(0x33564d57_0000_0010_8000_00aa00389b71);
pub(crate) const MFVideoFormat_H263: Guid =
    Guid::from_u128(0x33363248_0000_0010_8000_00aa00389b71);
pub(crate) const MFAudioFormat_PCM: Guid =
    Guid::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
pub(crate) const MFAudioFormat_Float: Guid =
    Guid::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
pub(crate) const MFAudioFormat_AAC: Guid =
    Guid::from_u128(0x00001610_0000_0010_8000_00aa00389b71);
pub(crate) const MFAudioFormat_DTS: Guid =
    Guid::from_u128(0x00000008_0000_0010_8000_00aa00389b71);
pub(crate) const MFAudioFormat_MP3: Guid =
    Guid::from_u128(0x00000055_0000_0010_8000_00aa00389b71);
pub(crate) const MFAudioFormat_WMAudioV8: Guid =
    Guid::from_u128(0x00000161_0000_0010_8000_00aa00389b71);
pub(crate) const MFAudioFormat_WMAudioV9: Guid =
    Guid::from_u128(0x00000162_0000_0010_8000_00aa00389b71);
pub(crate) const MFAudioFormat_ALAC: Guid =
    Guid::from_u128(0x00006c61_0000_0010_8000_00aa00389b71);
pub(crate) const MFAudioFormat_Opus: Guid =
    Guid::from_u128(0x0000704f_0000_0010_8000_00aa00389b71);
pub(crate) const MFAudioFormat_FLAC: Guid =
    Guid::from_u128(0x0000f1ac_0000_0010_8000_00aa00389b71);
pub(crate) const MFAudioFormat_Dolby_AC3: Guid =
    Guid::from_u128(0xe06d802c_db46_11cf_b4d1_00805f6cbbea);
pub(crate) const MFAudioFormat_Dolby_DDPlus: Guid =
    Guid::from_u128(0xa7fb87af_2d02_42fb_a4d4_05cd93843bdd);
pub(crate) const MFAudioFormat_Vorbis: Guid =
    Guid::from_u128(0x8d2fd10b_5841_4a6b_8905_588fec1aded9);
pub(crate) const MFTranscodeContainerType_MPEG4: Guid =
    Guid::from_u128(0xdc6cd05d_b9d0_40ef_bd35_fa622c1ab28a);

pub(crate) const MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE: Guid =
    Guid::from_u128(0xc60ac5fe_252a_478f_a0ef_bc8fa5f7cad3);
pub(crate) const MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID: Guid =
    Guid::from_u128(0x8ac3587a_4ae7_42d8_99e0_0a6013eef90f);
pub(crate) const MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME: Guid =
    Guid::from_u128(0x60d0e559_52f8_4fa2_bbce_acdb34a8ec01);
pub(crate) const MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK: Guid =
    Guid::from_u128(0x58f0aad8_22bf_4f8a_bb3d_d2c4978c6e2f);
