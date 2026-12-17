// Draws the Windows mouse pointer onto a copy of a desktop-duplication frame.
//
// Desktop Duplication hands out the desktop image without the pointer; the pointer's
// position and shape arrive separately. The vertex shader emits one triangle that covers
// the viewport, and the viewport is set to the pointer's rectangle, so the pixel shader
// runs only there. It reads the untouched desktop frame (t0), not the render target, which
// lets it invert the desktop under "inverting" pointers (the text I-beam) and work in the
// frame's own encoding.

cbuffer CursorParams : register(b0) {
    int2  cursor_origin;   // top-left of the pointer image in frame pixels (can be negative)
    int2  cursor_size;     // pointer image size in pixels
    uint  mode;            // 0 = 8-bit sRGB-encoded, 1 = scRGB linear (FP16), 2 = HDR10 PQ (Rec.2020)
    float sdr_white_nits;  // brightness of SDR white on an HDR desktop
    float _pad0;
    float _pad1;
};

Texture2D<float4> desktop        : register(t0);
Texture2D<float4> pointer_color  : register(t1); // sRGB-encoded colour, straight alpha
Texture2D<float4> pointer_invert : register(t2); // per channel: how much of the desktop to invert

static const float3x3 REC709_TO_REC2020 = float3x3(
    0.6274040, 0.3292820, 0.0433136,
    0.0690970, 0.9195400, 0.0113612,
    0.0163916, 0.0880132, 0.8955950
);
static const float3x3 REC2020_TO_REC709 = float3x3(
     1.6604910, -0.5876411, -0.0728499,
    -0.1245505,  1.1328999, -0.0083494,
    -0.0181508, -0.1005789,  1.1187297
);

static const float PQ_M1 = 0.1593017578125;
static const float PQ_M2 = 78.84375;
static const float PQ_C1 = 0.8359375;
static const float PQ_C2 = 18.8515625;
static const float PQ_C3 = 18.6875;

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

float3 srgb_to_linear(float3 c) {
    c = saturate(c);
    return lerp(c / 12.92, pow((c + 0.055) / 1.055, 2.4), step(0.04045, c));
}

float3 linear_to_srgb(float3 c) {
    c = saturate(c);
    return lerp(c * 12.92, 1.055 * pow(c, 1.0 / 2.4) - 0.055, step(0.0031308, c));
}

// An sRGB-encoded SDR colour, written in the frame's encoding.
float3 sdr_to_frame(float3 srgb) {
    if (mode == 1) {
        return srgb_to_linear(srgb) * (sdr_white_nits / 80.0);
    }
    if (mode == 2) {
        return linear_nits_to_pq(mul(REC709_TO_REC2020, srgb_to_linear(srgb)) * sdr_white_nits);
    }
    return srgb;
}

// A frame value as an sRGB-encoded SDR colour; anything brighter than SDR white clips.
float3 frame_to_sdr(float3 value) {
    if (mode == 1) {
        return linear_to_srgb(value * (80.0 / sdr_white_nits));
    }
    if (mode == 2) {
        return linear_to_srgb(mul(REC2020_TO_REC709, pq_to_linear_nits(value)) / sdr_white_nits);
    }
    return saturate(value);
}

float4 VS_Cursor(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}

float4 PS_Cursor(float4 pos : SV_Position) : SV_Target {
    int2 p = int2(pos.xy);
    int2 c = p - cursor_origin;
    if (c.x < 0 || c.y < 0 || c.x >= cursor_size.x || c.y >= cursor_size.y) {
        discard;
    }
    float4 color = pointer_color.Load(int3(c, 0));
    float3 invert = pointer_invert.Load(int3(c, 0)).rgb;
    bool inverts = max(invert.r, max(invert.g, invert.b)) > 0.0;
    if (color.a <= 0.0 && !inverts) {
        discard;
    }

    float4 dst = desktop.Load(int3(p, 0));
    float3 rgb = dst.rgb;
    if (inverts) {
        // XOR with the mask, done on the SDR picture: exact for the usual all-or-nothing masks.
        float3 sdr = frame_to_sdr(rgb);
        rgb = sdr_to_frame(sdr * (1.0 - invert) + (1.0 - sdr) * invert);
    }
    if (color.a > 0.0) {
        rgb = lerp(rgb, sdr_to_frame(color.rgb), color.a);
    }
    return float4(rgb, dst.a);
}
