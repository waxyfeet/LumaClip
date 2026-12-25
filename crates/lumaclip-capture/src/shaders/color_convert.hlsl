// LumaClip 3-Way Single-Pass GPU Color Conversion, 4-Tap Lanczos-2 Scaler & 64-Bin Nit Histogram
// Targets:
//   1. CS_ScrgbToP010    : DXGI_FORMAT_R16G16B16A16_FLOAT (scRGB linear, 1.0 = 80 nits) -> BT.2020 PQ P010 (TV/Limited Range)
//   2. CS_Rgb10PqToP010  : DXGI_FORMAT_R10G10B10A2_UNORM (already Rec.2020 PQ via Direct Flip MPO) -> BT.2020 PQ P010 (no double-PQ!)
//   3. CS_BgraToP010Pq   : DXGI_FORMAT_B8G8R8A8_UNORM (an SDR game that has an HDR display to itself) -> BT.2020 PQ P010
//   4. CS_BgraToP010Sdr  : DXGI_FORMAT_B8G8R8A8_UNORM (SDR Rec.709) -> BT.709 10-bit P010 (banding-free 10-bit SDR)
//   5. CS_BgraToNv12     : DXGI_FORMAT_B8G8R8A8_UNORM (SDR Rec.709) -> BT.709 8-bit NV12

cbuffer ConvertParams : register(b0) {
    uint src_width;
    uint src_height;
    uint dst_width;
    uint dst_height;
    uint collect_histogram; // 1 = accumulate 64-bin nit histogram this frame
    float sdr_white_nits;   // brightness of SDR white on the HDR display
    uint _pad1;
    uint _pad2;
};

Texture2D<float4> SrcTex : register(t0);

// P010 / NV12 UAV views bound on the same underlying ID3D11Texture2D
RWTexture2D<unorm float>  DstY  : register(u0); // R16_UNORM (P010) or R8_UNORM (NV12)
RWTexture2D<unorm float2> DstUV : register(u1); // R16G16_UNORM (P010) or R8G8_UNORM (NV12)
RWStructuredBuffer<uint>  NitHist : register(u2); // 64-bin logarithmic nit histogram

groupshared uint s_hist[64];

// Exact Rec.709 -> Rec.2020 linear primary matrix (ITU-R BT.2087)
static const float3x3 REC709_TO_REC2020 = float3x3(
    0.6274040, 0.3292820, 0.0433136,
    0.0690970, 0.9195400, 0.0113612,
    0.0163916, 0.0880132, 0.8955950
);

// SMPTE ST.2084 PQ constants
static const float PQ_M1 = 0.1593017578125;   // 2610 / 16384
static const float PQ_M2 = 78.84375;          // 2523 / 32
static const float PQ_C1 = 0.8359375;         // 3424 / 4096
static const float PQ_C2 = 18.8515625;        // 2413 / 128
static const float PQ_C3 = 18.6875;           // 2392 / 128

float3 linear_nits_to_pq(float3 nits) {
    float3 Y = saturate(nits / 10000.0);
    float3 Ym1 = pow(max(Y, 0.0), PQ_M1);
    return pow(saturate((PQ_C1 + PQ_C2 * Ym1) / (1.0 + PQ_C3 * Ym1)), PQ_M2);
}

float3 pq_to_linear_nits(float3 pq) {
    float3 Np = pow(saturate(pq), 1.0 / PQ_M2);
    float3 num = max(Np - PQ_C1, 0.0);
    float3 den = max(PQ_C2 - PQ_C3 * Np, 1e-6);
    return pow(num / den, 1.0 / PQ_M1) * 10000.0;
}

// Lanczos-2 kernel for sharp 4K -> 1440p / 1080p downscaling without HUD text blur
float lanczos2(float x) {
    x = abs(x);
    if (x < 1e-5) return 1.0;
    if (x >= 2.0) return 0.0;
    float pix = 3.14159265 * x;
    return (sin(pix) / pix) * (sin(pix * 0.5) / (pix * 0.5));
}

float4 sample_source(uint2 dst_xy) {
    if (src_width == dst_width && src_height == dst_height) {
        return SrcTex.Load(int3(dst_xy, 0));
    }

    float2 scale = float2(src_width, src_height) / float2(dst_width, dst_height);
    float2 src_pos = (float2(dst_xy) + 0.5) * scale - 0.5;
    int2 center = int2(floor(src_pos));
    float2 frac_pos = src_pos - float2(center);

    // 4x4 separable Lanczos-2 tap filter
    float4 acc = float4(0.0, 0.0, 0.0, 0.0);
    float w_sum = 0.0;

    [unroll]
    for (int dy = -1; dy <= 2; ++dy) {
        float wy = lanczos2(float(dy) - frac_pos.y);
        int sy = clamp(center.y + dy, 0, int(src_height) - 1);
        [unroll]
        for (int dx = -1; dx <= 2; ++dx) {
            float wx = lanczos2(float(dx) - frac_pos.x);
            float w = wx * wy;
            int sx = clamp(center.x + dx, 0, int(src_width) - 1);
            acc += SrcTex.Load(int3(sx, sy, 0)) * w;
            w_sum += w;
        }
    }
    // Clamp negative Lanczos-2 ringing overshoot to suppress sharp HUD edge halos
    return max(acc / max(w_sum, 1e-6), 0.0);
}

// One pixel of the output as linear Rec.2020 light in nits, from scRGB (linear Rec.709,
// 1.0 = 80 nits) or from sRGB, which is as bright as Windows shows SDR on the HDR display.
float3 sample_nits(uint2 dst_xy, bool is_srgb) {
    float3 c = sample_source(dst_xy).rgb;
    float white_nits = 80.0;
    if (is_srgb) {
        c = saturate(c);
        c = lerp(c / 12.92, pow((c + 0.055) / 1.055, 2.4), step(0.04045, c));
        white_nits = sdr_white_nits;
    }
    return max(mul(REC709_TO_REC2020, c), 0.0) * white_nits;
}

void record_nit_sample_shared(float3 rgb2020_nits) {
    // MaxRGB per SMPTE ST 2086 / MaxCLL definition
    float peak = max(rgb2020_nits.r, max(rgb2020_nits.g, rgb2020_nits.b));
    uint bin = 0;
    if (peak > 1.0) {
        float norm = log2(min(peak, 10000.0)) / 13.28771238; // log2(10000)
        bin = uint(clamp(floor(norm * 63.0), 0.0, 63.0));
    }
    InterlockedAdd(s_hist[bin], 1);
}

// Unrounded BT.2020 Non-Constant Luminance RGB (PQ [0..1]) -> normalized Y in [0..1], Cb/Cr in [-0.5..0.5]
float3 rgb_to_yuv_bt2020(float3 rgb) {
    float Y  =  0.262700 * rgb.r + 0.678000 * rgb.g + 0.059300 * rgb.b;
    float Cb = -0.139630 * rgb.r - 0.360370 * rgb.g + 0.500000 * rgb.b;
    float Cr =  0.500000 * rgb.r - 0.459786 * rgb.g - 0.040214 * rgb.b;
    return float3(Y, Cb, Cr);
}

// Unrounded BT.709 RGB [0..1] -> normalized Y in [0..1], Cb/Cr in [-0.5..0.5]
float3 rgb_to_yuv_bt709(float3 rgb) {
    float Y  =  0.212600 * rgb.r + 0.715200 * rgb.g + 0.072200 * rgb.b;
    float Cb = -0.114572 * rgb.r - 0.385428 * rgb.g + 0.500000 * rgb.b;
    float Cr =  0.500000 * rgb.r - 0.454153 * rgb.g - 0.045847 * rgb.b;
    return float3(Y, Cb, Cr);
}

// Quantize once to exact 10-bit P010 TV/Limited range (bits [5:0] strictly 0)
float quantize_y_p010(float Y) {
    return round(clamp(64.0 + 876.0 * Y, 64.0, 940.0)) * (64.0 / 65535.0);
}

float2 quantize_uv_p010(float2 cbcr) {
    return round(clamp(512.0 + 896.0 * cbcr, 64.0, 960.0)) * (64.0 / 65535.0);
}

float quantize_y_nv12(float Y) {
    return round(clamp(16.0 + 219.0 * Y, 16.0, 235.0)) / 255.0;
}

float2 quantize_uv_nv12(float2 cbcr) {
    return round(clamp(128.0 + 224.0 * cbcr, 16.0, 240.0)) / 255.0;
}

// Each thread processes one 2x2 pixel quad -> 4 Y samples + 1 UV sample.
// `is_srgb` is a constant in both callers, so each is compiled for its own kind of picture.
void linear_to_p010_pq(uint2 uv_xy, uint gidx, bool is_srgb) {
    if (gidx < 64) {
        s_hist[gidx] = 0;
    }
    GroupMemoryBarrierWithGroupSync();

    uint2 base_xy = uv_xy * 2;
    if (base_xy.x + 1 < dst_width && base_xy.y + 1 < dst_height) {
        float3 nits00 = sample_nits(base_xy + uint2(0, 0), is_srgb);
        float3 nits10 = sample_nits(base_xy + uint2(1, 0), is_srgb);
        float3 nits01 = sample_nits(base_xy + uint2(0, 1), is_srgb);
        float3 nits11 = sample_nits(base_xy + uint2(1, 1), is_srgb);

        // Subsample histogram at 1/4 resolution (1 per 2x2 quad) accumulated in threadgroup shared memory
        if (collect_histogram != 0 && ((uv_xy.x & 1) == 0) && ((uv_xy.y & 1) == 0)) {
            record_nit_sample_shared(nits00);
        }

        float3 yuv00 = rgb_to_yuv_bt2020(linear_nits_to_pq(nits00));
        float3 yuv10 = rgb_to_yuv_bt2020(linear_nits_to_pq(nits10));
        float3 yuv01 = rgb_to_yuv_bt2020(linear_nits_to_pq(nits01));
        float3 yuv11 = rgb_to_yuv_bt2020(linear_nits_to_pq(nits11));

        DstY[base_xy + uint2(0, 0)] = quantize_y_p010(yuv00.x);
        DstY[base_xy + uint2(1, 0)] = quantize_y_p010(yuv10.x);
        DstY[base_xy + uint2(0, 1)] = quantize_y_p010(yuv01.x);
        DstY[base_xy + uint2(1, 1)] = quantize_y_p010(yuv11.x);

        // BT.2020 Chroma Siting Type 2 (Top-Left co-sited) averaged in unrounded space, quantized once
        float2 cbcr = yuv00.yz * 0.5 + yuv10.yz * 0.25 + yuv01.yz * 0.25;
        DstUV[uv_xy] = quantize_uv_p010(cbcr);
    }

    GroupMemoryBarrierWithGroupSync();
    if (collect_histogram != 0 && gidx < 64) {
        uint count = s_hist[gidx];
        if (count != 0) {
            InterlockedAdd(NitHist[gidx], count);
        }
    }
}

[numthreads(16, 16, 1)]
void CS_ScrgbToP010(uint3 tid : SV_DispatchThreadID, uint gidx : SV_GroupIndex) {
    linear_to_p010_pq(tid.xy, gidx, false);
}

[numthreads(16, 16, 1)]
void CS_BgraToP010Pq(uint3 tid : SV_DispatchThreadID, uint gidx : SV_GroupIndex) {
    linear_to_p010_pq(tid.xy, gidx, true);
}

[numthreads(16, 16, 1)]
void CS_Rgb10PqToP010(uint3 tid : SV_DispatchThreadID, uint gidx : SV_GroupIndex) {
    if (gidx < 64) {
        s_hist[gidx] = 0;
    }
    GroupMemoryBarrierWithGroupSync();

    uint2 uv_xy = tid.xy;
    uint2 base_xy = uv_xy * 2;
    if (base_xy.x + 1 < dst_width && base_xy.y + 1 < dst_height) {
        // Input is ALREADY Rec.2020 PQ [0..1] — NEVER double-apply PQ!
        float3 pq00 = saturate(sample_source(base_xy + uint2(0, 0)).rgb);
        float3 pq10 = saturate(sample_source(base_xy + uint2(1, 0)).rgb);
        float3 pq01 = saturate(sample_source(base_xy + uint2(0, 1)).rgb);
        float3 pq11 = saturate(sample_source(base_xy + uint2(1, 1)).rgb);

        if (collect_histogram != 0 && ((uv_xy.x & 1) == 0) && ((uv_xy.y & 1) == 0)) {
            record_nit_sample_shared(pq_to_linear_nits(pq00));
        }

        float3 yuv00 = rgb_to_yuv_bt2020(pq00);
        float3 yuv10 = rgb_to_yuv_bt2020(pq10);
        float3 yuv01 = rgb_to_yuv_bt2020(pq01);
        float3 yuv11 = rgb_to_yuv_bt2020(pq11);

        DstY[base_xy + uint2(0, 0)] = quantize_y_p010(yuv00.x);
        DstY[base_xy + uint2(1, 0)] = quantize_y_p010(yuv10.x);
        DstY[base_xy + uint2(0, 1)] = quantize_y_p010(yuv01.x);
        DstY[base_xy + uint2(1, 1)] = quantize_y_p010(yuv11.x);

        float2 cbcr = yuv00.yz * 0.5 + yuv10.yz * 0.25 + yuv01.yz * 0.25;
        DstUV[uv_xy] = quantize_uv_p010(cbcr);
    }

    GroupMemoryBarrierWithGroupSync();
    if (collect_histogram != 0 && gidx < 64) {
        uint count = s_hist[gidx];
        if (count != 0) {
            InterlockedAdd(NitHist[gidx], count);
        }
    }
}

[numthreads(16, 16, 1)]
void CS_BgraToP010Sdr(uint3 tid : SV_DispatchThreadID) {
    uint2 uv_xy = tid.xy;
    uint2 base_xy = uv_xy * 2;
    if (base_xy.x + 1 >= dst_width || base_xy.y + 1 >= dst_height) return;

    float3 rgb00 = saturate(sample_source(base_xy + uint2(0, 0)).rgb);
    float3 rgb10 = saturate(sample_source(base_xy + uint2(1, 0)).rgb);
    float3 rgb01 = saturate(sample_source(base_xy + uint2(0, 1)).rgb);
    float3 rgb11 = saturate(sample_source(base_xy + uint2(1, 1)).rgb);

    float3 yuv00 = rgb_to_yuv_bt709(rgb00);
    float3 yuv10 = rgb_to_yuv_bt709(rgb10);
    float3 yuv01 = rgb_to_yuv_bt709(rgb01);
    float3 yuv11 = rgb_to_yuv_bt709(rgb11);

    DstY[base_xy + uint2(0, 0)] = quantize_y_p010(yuv00.x);
    DstY[base_xy + uint2(1, 0)] = quantize_y_p010(yuv10.x);
    DstY[base_xy + uint2(0, 1)] = quantize_y_p010(yuv01.x);
    DstY[base_xy + uint2(1, 1)] = quantize_y_p010(yuv11.x);

    // BT.709 Left (0, 0.5) chroma siting in unrounded space, quantized once to exact P010
    float2 cbcr = 0.5 * (yuv00.yz + yuv01.yz);
    DstUV[uv_xy] = quantize_uv_p010(cbcr);
}

[numthreads(16, 16, 1)]
void CS_BgraToNv12(uint3 tid : SV_DispatchThreadID) {
    uint2 uv_xy = tid.xy;
    uint2 base_xy = uv_xy * 2;
    if (base_xy.x + 1 >= dst_width || base_xy.y + 1 >= dst_height) return;

    float3 rgb00 = saturate(sample_source(base_xy + uint2(0, 0)).rgb);
    float3 rgb10 = saturate(sample_source(base_xy + uint2(1, 0)).rgb);
    float3 rgb01 = saturate(sample_source(base_xy + uint2(0, 1)).rgb);
    float3 rgb11 = saturate(sample_source(base_xy + uint2(1, 1)).rgb);

    float3 yuv00 = rgb_to_yuv_bt709(rgb00);
    float3 yuv10 = rgb_to_yuv_bt709(rgb10);
    float3 yuv01 = rgb_to_yuv_bt709(rgb01);
    float3 yuv11 = rgb_to_yuv_bt709(rgb11);

    DstY[base_xy + uint2(0, 0)] = quantize_y_nv12(yuv00.x);
    DstY[base_xy + uint2(1, 0)] = quantize_y_nv12(yuv10.x);
    DstY[base_xy + uint2(0, 1)] = quantize_y_nv12(yuv01.x);
    DstY[base_xy + uint2(1, 1)] = quantize_y_nv12(yuv11.x);

    // BT.709 Left (0, 0.5) chroma siting in unrounded space
    float2 cbcr = 0.5 * (yuv00.yz + yuv01.yz);
    DstUV[uv_xy] = quantize_uv_nv12(cbcr);
}
