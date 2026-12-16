// Todo lo que dibuja el motor. Las texturas van con el color ya multiplicado por alfa (premultiplicado).
cbuffer Params : register(b0) {
    float4 corner[4]; // xy: posición en pantalla (-1 a 1), zw: uv
    float4 p0, p1, p2, p3;
};
Texture2D t0 : register(t0);
Texture2D t1 : register(t1);
Texture2D t2 : register(t2);
Texture3D t3 : register(t3);
SamplerState lin : register(s0);
SamplerState pnt : register(s1);
SamplerState wrap : register(s2);

struct V { float4 pos : SV_Position; float2 uv : TEXCOORD0; };

V vs(uint id : SV_VertexID) {
    V o;
    o.pos = float4(corner[id].xy, 0, 1);
    o.uv = corner[id].zw;
    return o;
}

static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
static const float PI = 3.14159265;

float4 straight(float4 c) { return c.a > 0.0001 ? float4(c.rgb / c.a, c.a) : 0; }
float4 premul(float3 rgb, float a) { a = saturate(a); return float4(saturate(rgb) * a, a); }
// afuera de la textura, transparente
float4 inside(Texture2D t, float2 uv) { return all(uv >= 0 && uv <= 1) ? t.Sample(lin, uv) : 0; }

float4 ps_copy(V i) : SV_Target { return t0.Sample(lin, i.uv); }
float4 ps_opaque(V i) : SV_Target { return float4(t0.Sample(lin, i.uv).rgb, 1); }
float4 ps_border(V i) : SV_Target { return inside(t0, i.uv); }
float4 ps_solid(V i) : SV_Target { return p0; }
float4 ps_wrap(V i) : SV_Target { return t0.Sample(wrap, i.uv); }

// ---- escalado: p0.x = 0 bilineal, 1 punto, 2 bicúbico, 3 lanczos, 4 área; p0.y = no distorsionar el centro (razón)
float cubic(float x) {
    x = abs(x);
    return x < 1 ? (1.5 * x - 2.5) * x * x + 1 : x < 2 ? ((-0.5 * x + 2.5) * x - 4) * x + 2 : 0;
}
float lanczos(float x) {
    x = abs(x);
    if (x < 0.0001) return 1;
    return x >= 3 ? 0 : 3 * sin(PI * x) * sin(PI * x / 3) / (PI * PI * x * x);
}
float4 kernel(float2 uv, int radius, bool lz) {
    float2 size;
    t0.GetDimensions(size.x, size.y);
    float2 pos = uv * size - 0.5, base = floor(pos), f = pos - base;
    float4 sum = 0;
    float total = 0;
    [loop] for (int y = 1 - radius; y <= radius; y++)
        [loop] for (int x = 1 - radius; x <= radius; x++) {
            float2 d = float2(x, y) - f;
            float w = lz ? lanczos(d.x) * lanczos(d.y) : cubic(d.x) * cubic(d.y);
            sum += w * t0.SampleLevel(pnt, (base + float2(x, y) + 0.5) / size, 0);
            total += w;
        }
    sum /= total;
    sum.a = saturate(sum.a);
    return float4(clamp(sum.rgb, 0, sum.a), sum.a);
}
float4 ps_scale(V i) : SV_Target {
    float2 uv = i.uv, dx = ddx(i.uv), dy = ddy(i.uv);
    if (p0.y > 0) {
        float x = uv.x * 2 - 1;
        uv.x = (p0.y * x + (1 - p0.y) * x * x * x) * 0.5 + 0.5;
    }
    int mode = (int)p0.x;
    if (mode == 1) return t0.SampleLevel(pnt, uv, 0);
    if (mode == 2) return kernel(uv, 2, false);
    if (mode == 3) return kernel(uv, 3, true);
    if (mode == 4) {
        float4 s = 0;
        [loop] for (int y = 0; y < 4; y++)
            [loop] for (int x = 0; x < 4; x++)
                s += t0.SampleLevel(lin, uv + dx * ((x + 0.5) / 4 - 0.5) + dy * ((y + 0.5) / 4 - 0.5), 0);
        return s / 16;
    }
    return t0.SampleLevel(lin, uv, 0);
}

// ---- entrada y salida de video. p0.x = 1 rango completo, p0.y = 1 BT.601
float4 ps_nv12(V i) : SV_Target {
    float y = t0.Sample(lin, i.uv).r;
    float2 c = t1.Sample(lin, i.uv).rg - 0.5;
    if (p0.x < 0.5) { y = (y - 16.0 / 255) * 255 / 219; c *= 255.0 / 224; }
    float3 rgb = p0.y > 0.5
        ? float3(y + 1.402 * c.y, y - 0.344136 * c.x - 0.714136 * c.y, y + 1.772 * c.x)
        : float3(y + 1.5748 * c.y, y - 0.187324 * c.x - 0.468124 * c.y, y + 1.8556 * c.x);
    return float4(saturate(rgb), 1);
}
// de una cámara: cada punto de la textura trae dos de la imagen (Y0 U Y1 V), en BT.601 limitado
float4 ps_yuyv(V i) : SV_Target {
    uint w, h;
    t0.GetDimensions(w, h);
    uint2 p = uint2(i.uv * float2(w * 2, h));
    float4 a = t0.Load(int3(p.x / 2, p.y, 0));
    bool odd = p.x & 1;
    float2 c = odd ? (a.ga + t0.Load(int3(min(p.x / 2 + 1, w - 1), p.y, 0)).ga) / 2 : a.ga;
    float y = ((odd ? a.b : a.r) - 16.0 / 255) * 255 / 219;
    c = (c - 128.0 / 255) * 255 / 224;
    return float4(saturate(float3(y + 1.402 * c.y, y - 0.344136 * c.x - 0.714136 * c.y, y + 1.772 * c.x)), 1);
}
float4 ps_premul(V i) : SV_Target { float4 c = t0.Sample(lin, i.uv); return float4(c.rgb * c.a, c.a); }
float4 ps_y(V i) : SV_Target { return (16 + 219 * dot(t0.Sample(lin, i.uv).rgb, LUMA)) / 255; }
float4 ps_uv(V i) : SV_Target {
    float3 c = t0.Sample(lin, i.uv).rgb;
    float y = dot(c, LUMA);
    return float4((128 + 224 * (c.b - y) / 1.8556) / 255, (128 + 224 * (c.r - y) / 1.5748) / 255, 0, 0);
}

// ---- filtros
float3 tune(float3 c, float gamma, float contrast, float brightness) {
    c = pow(max(c, 0), gamma < 0 ? 1 - gamma : 1 / (1 + gamma));
    return (c - 0.5) * (contrast < 0 ? 1 / (1 - contrast) : 1 + contrast) + 0.5 + brightness;
}
// p0 gamma, contraste, brillo, opacidad; p1 saturación, tono; p2 multiplicar; p3 sumar
float4 ps_color(V i) : SV_Target {
    float4 c = straight(t0.Sample(lin, i.uv));
    float3 rgb = tune(c.rgb, p0.x, p0.y, p0.z);
    rgb = lerp(dot(rgb, LUMA).xxx, rgb, 1 + p1.x);
    float s, k;
    sincos(radians(p1.y), s, k);
    float3 axis = 0.57735027; // girar el tono es rotar alrededor del gris
    rgb = rgb * k + cross(axis, rgb) * s + axis * dot(axis, rgb) * (1 - k);
    return premul(rgb * p2.rgb + p3.rgb, c.a * p0.w);
}
// p0.x cuánto, p0.y lado del cubo
float4 ps_lut(V i) : SV_Target {
    float4 c = straight(t0.Sample(lin, i.uv));
    float3 l = t3.Sample(lin, saturate(c.rgb) * (p0.y - 1) / p0.y + 0.5 / p0.y).rgb;
    return premul(lerp(c.rgb, l, p0.x), c.a);
}
// p0 tipo, opacidad, escala uv de la máscara; p1 color
float4 ps_mask(V i) : SV_Target {
    float4 c = t0.Sample(lin, i.uv);
    float4 m = inside(t1, (i.uv - 0.5) * p0.zw + 0.5);
    int kind = (int)p0.x;
    if (kind == 0) return c * saturate(dot(m.rgb * p1.rgb, 1.0 / 3)) * p0.y;
    if (kind == 1) return c * m.a * p0.y;
    c = straight(c);
    m = float4(straight(m).rgb * p1.rgb, m.a * p0.y);
    float3 r = kind == 2 ? c.rgb * m.rgb : kind == 3 ? c.rgb + m.rgb : c.rgb - m.rgb;
    return premul(lerp(c.rgb, r, m.a), c.a);
}
// p0 similitud, suavidad, derrame, opacidad; p1 contraste, brillo, gamma; p2 color
float2 chroma(float3 c) { return float2(dot(c, float3(-0.100644, -0.338572, 0.439216)), dot(c, float3(0.439216, -0.398942, -0.040274))); }
float4 ps_chroma(V i) : SV_Target {
    float2 px;
    t0.GetDimensions(px.x, px.y);
    px = 1 / px;
    float4 c = straight(t0.Sample(lin, i.uv));
    float2 key = chroma(p2.rgb);
    // el croma promediado con los vecinos: las cámaras lo mandan a media resolución
    float d = 0;
    [loop] for (int y = -1; y <= 1; y++)
        [loop] for (int x = -1; x <= 1; x++)
            d += distance(chroma(straight(t0.SampleLevel(lin, i.uv + float2(x, y) * px, 0)).rgb), key);
    d = d / 9 - p0.x;
    float a = pow(saturate(d / max(p0.y, 0.0001)), 1.5), spill = pow(saturate(d / max(p0.z, 0.0001)), 1.5);
    float3 rgb = lerp(dot(c.rgb, LUMA).xxx, c.rgb, spill);
    return premul(tune(rgb, p1.z, p1.x, p1.y), c.a * a * p0.w);
}
float4 ps_colorkey(V i) : SV_Target {
    float4 c = straight(t0.Sample(lin, i.uv));
    float a = saturate((distance(c.rgb, p2.rgb) - p0.x) / max(p0.y, 0.0001));
    return premul(tune(c.rgb, p1.z, p1.x, p1.y), c.a * a * p0.w);
}
// p0 mínimo, suavidad mínimo, máximo, suavidad máximo
float4 ps_lumakey(V i) : SV_Target {
    float4 c = t0.Sample(lin, i.uv);
    float l = dot(straight(c).rgb, LUMA);
    float lo = p0.y > 0 ? smoothstep(p0.x, p0.x + p0.y, l) : step(p0.x, l);
    float hi = p0.w > 0 ? 1 - smoothstep(p0.z - p0.w, p0.z, l) : step(l, p0.z);
    return c * lo * hi;
}
float4 ps_sharpen(V i) : SV_Target {
    float2 px;
    t0.GetDimensions(px.x, px.y);
    px = 1 / px;
    float4 c = t0.Sample(lin, i.uv), around = 0;
    [loop] for (int y = -1; y <= 1; y++)
        [loop] for (int x = -1; x <= 1; x++)
            if (x != 0 || y != 0) around += t0.SampleLevel(lin, i.uv + float2(x, y) * px, 0);
    return float4(clamp(c.rgb * (1 + 8 * p0.x) - around.rgb * p0.x, 0, c.a), c.a);
}
// gaussiano en una dirección: p0.xy el paso de un píxel, p0.z el radio. Cada muestra junta dos píxeles.
// p1: forma, tamaño, borde, al revés; p2.xy: centro. El radio cambia de a poco en el borde, así no se ve doble.
float blur_at(float2 uv) {
    if (p1.x < 0.5) return 1;
    float2 size;
    t0.GetDimensions(size.x, size.y);
    float2 d = abs(uv - p2.xy) * 2;
    float far = p1.x < 1.5 ? length(d * size / min(size.x, size.y)) : p1.x < 2.5 ? length(d) : p1.x < 3.5 ? max(d.x, d.y) : p1.x < 4.5 ? d.y : d.x;
    float soft = max(p1.z, 0.002) / 2, m = smoothstep(p1.y - soft, p1.y + soft, far);
    return p1.w > 0.5 ? 1 - m : m;
}
float4 ps_blur(V i) : SV_Target {
    float4 sum = t0.SampleLevel(lin, i.uv, 0);
    float total = 1, radius = p0.z * blur_at(i.uv), k = -2 / max(radius * radius, 0.0001);
    [loop] for (float x = 1; x <= radius * 1.5; x += 2) {
        float a = exp(k * x * x), b = exp(k * (x + 1) * (x + 1)), w = a + b;
        float2 d = p0.xy * (x + b / max(w, 1e-9));
        sum += w * (t0.SampleLevel(lin, i.uv + d, 0) + t0.SampleLevel(lin, i.uv - d, 0));
        total += 2 * w;
    }
    return sum / total;
}
// la entrada es scRGB (1.0 = 80 nits, lineal). p0 tipo (2: tal cual, sin pasarse del blanco), blanco SDR, máximo de entrada en nits
float3 srgb(float3 c) { c = saturate(c); return c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1 / 2.4) - 0.055; }
float4 ps_tonemap(V i) : SV_Target {
    float4 c = t0.Sample(lin, i.uv);
    float3 rgb = max(c.rgb, 0) * 80 / p0.y;
    float top = p0.z / p0.y;
    if (p0.x < 0.5) rgb = rgb * (1 + rgb / (top * top)) / (1 + rgb);
    else if (p0.x > 1.5) rgb /= max(1, max(max(rgb.r, rgb.g), rgb.b));
    else {
        float m = max(max(rgb.r, rgb.g), rgb.b);
        rgb *= m > 0.0001 ? (m * (1 + m / (top * top)) / (1 + m)) / m : 0;
    }
    return float4(srgb(rgb) * c.a, c.a);
}

// ---- transiciones: t0 la escena que sale, t1 la que entra, p0.x el avance de 0 a 1
float4 ps_fade(V i) : SV_Target { return lerp(t0.Sample(lin, i.uv), t1.Sample(lin, i.uv), p0.x); }
// p0.yz hacia dónde se mueve; p0.w = 1 entra la nueva por encima, 0 se va la vieja
float4 ps_swipe(V i) : SV_Target {
    float2 dir = p0.yz;
    float2 uv = p0.w > 0.5 ? i.uv + dir * (1 - p0.x) : i.uv - dir * p0.x;
    bool in_ = all(uv >= 0 && uv <= 1);
    if (p0.w > 0.5) return in_ ? t1.Sample(lin, uv) : t0.Sample(lin, i.uv);
    return in_ ? t0.Sample(lin, uv) : t1.Sample(lin, i.uv);
}
float4 ps_slide(V i) : SV_Target {
    float2 uv = i.uv - p0.yz * p0.x;
    return all(uv >= 0 && uv <= 1) ? t0.Sample(lin, uv) : t1.Sample(lin, uv + p0.yz);
}
// p0.y en qué momento está el color pleno; p1 color
float4 ps_fadecolor(V i) : SV_Target {
    return p0.x < p0.y ? lerp(t0.Sample(lin, i.uv), p1, p0.x / p0.y) : lerp(p1, t1.Sample(lin, i.uv), (p0.x - p0.y) / max(1 - p0.y, 0.0001));
}

float hash(float2 p) { return frac(sin(dot(p, float2(127.1, 311.7))) * 43758.5453); }
float noise(float2 p) {
    float2 c = floor(p), f = frac(p);
    f = f * f * (3 - 2 * f);
    return lerp(lerp(hash(c), hash(c + float2(1, 0)), f.x), lerp(hash(c + float2(0, 1)), hash(c + 1), f.x), f.y);
}
float clouds(float2 p) { return (noise(p) * 4 + noise(p * 2) * 2 + noise(p * 4)) / 7; }

// cada patrón da, de 0 a 1, en qué momento aparece cada punto
float pattern(int kind, float2 uv) {
    float2 c = uv - 0.5, sq = float2(c.x * 16 / 9, c.y);
    float r = length(sq), ang = atan2(c.x, -c.y) / (2 * PI);
    ang = ang < 0 ? ang + 1 : ang;
    switch (kind) {
        case 0: return uv.x;
        case 1: return uv.y;
        case 2: return (uv.x + uv.y) / 2;
        case 3: return (1 - uv.x + uv.y) / 2;
        case 4: return ang;
        case 5: return r / 1.02;
        case 6: return max(abs(sq.x), abs(sq.y)) / 0.889;
        case 7: return abs(c.x) * 2;
        case 8: return abs(c.y) * 2;
        case 9: return max(uv.x, uv.y);
        case 10: return max(1 - uv.x, uv.y);
        case 11: return max(uv.x, 1 - uv.y);
        case 12: return max(1 - uv.x, 1 - uv.y);
        case 13: return frac(uv.y * 10);
        case 14: return frac(uv.x * 16);
        case 15: { float2 g = floor(uv * float2(16, 9)); float2 f = frac(uv * float2(16, 9)); return fmod(g.x + g.y, 2) < 0.5 ? f.x / 2 : 0.5 + f.x / 2; }
        case 16: return length(frac(uv * float2(16, 9)) - 0.5) / 0.7072;
        case 17: { float2 f = abs(frac(uv * float2(16, 9)) - 0.5); return max(f.x, f.y) * 2; }
        case 18: return (uv.x + abs(frac(uv.y * 8) - 0.5) * 0.2) / 1.1;
        case 19: return (uv.y + abs(frac(uv.x * 14) - 0.5) * 0.2) / 1.1;
        case 20: return (uv.x + 0.06 * sin(uv.y * 9 * PI) + 0.06) / 1.12;
        case 21: return frac(ang + r * 3) * 0.35 + saturate(r / 1.02) * 0.65;
        case 22: return frac(ang * 4);
        case 23: return abs(frac(ang * 12) - 0.5) * 2 * 0.4 + saturate(r / 1.02) * 0.6;
        case 24: return (abs(c.x) * 2 + uv.y * uv.y) / 2;
        case 25: return saturate((clouds(uv * float2(8, 4.5)) - 0.1) / 0.8);
        default: return saturate(clouds(uv * float2(5, 3)) * 0.5 + r / 1.02 * 0.5);
    }
}
// p0 avance, suavidad, patrón (-1: la imagen t2), invertir
float4 ps_wipe(V i) : SV_Target {
    float v = p0.z < 0 ? dot(t2.Sample(lin, i.uv).rgb, LUMA) : saturate(pattern((int)p0.z, i.uv));
    if (p0.w > 0.5) v = 1 - v;
    float s = max(p0.y, 0.001);
    return lerp(t0.Sample(lin, i.uv), t1.Sample(lin, i.uv), smoothstep(0, 1, saturate((p0.x * (1 + s) - v) / s)));
}
// t2 el video. p0.x = 1 ya pasó el punto de cambio, p0.y mate: 0 no, 1 a la derecha, 2 abajo, p0.z invertir, p0.w = 1 hay video
float4 ps_stinger(V i) : SV_Target {
    float4 a = t0.Sample(lin, i.uv), b = t1.Sample(lin, i.uv);
    if (p0.w < 0.5) return p0.x > 0.5 ? b : a;
    float2 part = p0.y > 1.5 ? float2(1, 0.5) : p0.y > 0.5 ? float2(0.5, 1) : 1;
    float4 s = t2.Sample(lin, i.uv * part);
    float k = p0.x;
    if (p0.y > 0.5) {
        k = dot(t2.Sample(lin, i.uv * part + (1 - part)).rgb, LUMA);
        k = p0.z > 0.5 ? 1 - k : k;
    }
    return s + lerp(a, b, k) * (1 - s.a);
}
