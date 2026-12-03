export interface WebGLBlitLayer {
  video: HTMLVideoElement;
  dx: number;
  dy: number;
  alpha: number;
}

export interface WebGLBlitParams {
  destW: number;
  destH: number;
  contentW: number;
  contentH: number;
  frameW: number;
  frameH: number;
  focusX: number;
  focusY: number;
  scale: number;
  velX: number;
  velY: number;
  velScale: number;
  layers: WebGLBlitLayer[];
}

const VERT_SRC = `#version 300 es
precision highp float;
const vec2 POS[3] = vec2[3](vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
out vec2 vUv;
void main() {
  vec2 p = POS[gl_VertexID];
  vUv = vec2(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
  gl_Position = vec4(p, 0.0, 1.0);
}
`;

const FRAG_SRC = `#version 300 es
precision highp float;
in vec2 vUv;
out vec4 fragColor;

uniform sampler2D uTex0;
uniform sampler2D uTex1;
uniform int uLayerCount;
uniform vec3 uLayer0; // dx, dy, alpha
uniform vec3 uLayer1; // dx, dy, alpha
uniform vec2 uAspect0; // scaleX, scaleY for contained draw
uniform vec2 uAspect1;
uniform vec2 uUvMin;
uniform vec2 uUvSpan;
uniform vec3 uVel; // velX, velY, velScale per frame

vec4 sampleContained(sampler2D tex, vec2 uv, vec2 shift, vec2 fitScale) {
  vec2 p = uv - shift;
  vec2 local = (p - 0.5) / max(fitScale, vec2(0.0001)) + 0.5;
  if (local.x < 0.0 || local.x > 1.0 || local.y < 0.0 || local.y > 1.0) {
    return vec4(0.0, 0.0, 0.0, 1.0);
  }
  return texture(tex, local);
}

vec4 sampleScene(vec2 uv) {
  vec4 c0 = sampleContained(uTex0, uv, uLayer0.xy, uAspect0);
  if (uLayerCount <= 1) {
    return vec4(c0.rgb * uLayer0.z, 1.0);
  }
  vec4 c1 = sampleContained(uTex1, uv, uLayer1.xy, uAspect1);
  vec3 mixed = c0.rgb * uLayer0.z + c1.rgb * uLayer1.z;
  return vec4(mixed, 1.0);
}

void main() {
  vec2 baseUv = uUvMin + vUv * uUvSpan;
  vec2 radial = (vUv - 0.5) * uVel.z * 0.35;
  vec2 blurVec = clamp(uVel.xy * 0.45 + radial, vec2(-0.04), vec2(0.04));
  float mag = length(blurVec);
  if (mag < 0.0008) {
    fragColor = sampleScene(baseUv);
    return;
  }
  vec4 acc = vec4(0.0);
  for (int i = -2; i <= 2; i++) {
    float t = float(i) * 0.25;
    acc += sampleScene(clamp(baseUv + blurVec * t, vec2(0.0), vec2(1.0)));
  }
  fragColor = vec4(acc.rgb * 0.2, 1.0);
}
`;

interface GlUniforms {
  uTex0: WebGLUniformLocation | null;
  uTex1: WebGLUniformLocation | null;
  uLayerCount: WebGLUniformLocation | null;
  uLayer0: WebGLUniformLocation | null;
  uLayer1: WebGLUniformLocation | null;
  uAspect0: WebGLUniformLocation | null;
  uAspect1: WebGLUniformLocation | null;
  uUvMin: WebGLUniformLocation | null;
  uUvSpan: WebGLUniformLocation | null;
  uVel: WebGLUniformLocation | null;
}

class WebGL2VideoBlitter {
  readonly surface: HTMLCanvasElement;
  private readonly gl: WebGL2RenderingContext;
  private readonly program: WebGLProgram;
  private readonly vao: WebGLVertexArrayObject | null;
  private readonly tex0: WebGLTexture;
  private readonly tex1: WebGLTexture;
  private readonly u: GlUniforms;

  private constructor(
    surface: HTMLCanvasElement,
    gl: WebGL2RenderingContext,
    program: WebGLProgram,
    vao: WebGLVertexArrayObject | null,
    tex0: WebGLTexture,
    tex1: WebGLTexture,
    u: GlUniforms,
  ) {
    this.surface = surface;
    this.gl = gl;
    this.program = program;
    this.vao = vao;
    this.tex0 = tex0;
    this.tex1 = tex1;
    this.u = u;
  }

  static create(): WebGL2VideoBlitter | null {
    if (typeof document === "undefined") return null;
    const surface = document.createElement("canvas");
    surface.width = 2;
    surface.height = 2;
    const gl = surface.getContext("webgl2", {
      alpha: false,
      antialias: false,
      depth: false,
      stencil: false,
      preserveDrawingBuffer: false,
      powerPreference: "high-performance",
    });
    if (!gl) return null;

    const compile = (type: number, src: string): WebGLShader | null => {
      const sh = gl.createShader(type);
      if (!sh) return null;
      gl.shaderSource(sh, src);
      gl.compileShader(sh);
      if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
        gl.deleteShader(sh);
        return null;
      }
      return sh;
    };

    const vs = compile(gl.VERTEX_SHADER, VERT_SRC);
    const fs = compile(gl.FRAGMENT_SHADER, FRAG_SRC);
    if (!vs || !fs) {
      if (vs) gl.deleteShader(vs);
      if (fs) gl.deleteShader(fs);
      return null;
    }

    const program = gl.createProgram();
    if (!program) {
      gl.deleteShader(vs);
      gl.deleteShader(fs);
      return null;
    }
    gl.attachShader(program, vs);
    gl.attachShader(program, fs);
    gl.linkProgram(program);
    gl.deleteShader(vs);
    gl.deleteShader(fs);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      gl.deleteProgram(program);
      return null;
    }

    const makeTex = (): WebGLTexture | null => {
      const t = gl.createTexture();
      if (!t) return null;
      gl.bindTexture(gl.TEXTURE_2D, t);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
      return t;
    };

    const tex0 = makeTex();
    const tex1 = makeTex();
    if (!tex0 || !tex1) {
      if (tex0) gl.deleteTexture(tex0);
      if (tex1) gl.deleteTexture(tex1);
      gl.deleteProgram(program);
      return null;
    }

    const vao = gl.createVertexArray();
    const u: GlUniforms = {
      uTex0: gl.getUniformLocation(program, "uTex0"),
      uTex1: gl.getUniformLocation(program, "uTex1"),
      uLayerCount: gl.getUniformLocation(program, "uLayerCount"),
      uLayer0: gl.getUniformLocation(program, "uLayer0"),
      uLayer1: gl.getUniformLocation(program, "uLayer1"),
      uAspect0: gl.getUniformLocation(program, "uAspect0"),
      uAspect1: gl.getUniformLocation(program, "uAspect1"),
      uUvMin: gl.getUniformLocation(program, "uUvMin"),
      uUvSpan: gl.getUniformLocation(program, "uUvSpan"),
      uVel: gl.getUniformLocation(program, "uVel"),
    };
    return new WebGL2VideoBlitter(surface, gl, program, vao, tex0, tex1, u);
  }

  private fitScale(v: HTMLVideoElement, contentW: number, contentH: number): [number, number] {
    const vw = Math.max(1, v.videoWidth);
    const vh = Math.max(1, v.videoHeight);
    const s = Math.min(contentW / vw, contentH / vh);
    return [(vw * s) / Math.max(1, contentW), (vh * s) / Math.max(1, contentH)];
  }

  render(p: WebGLBlitParams): HTMLCanvasElement | null {
    const gl = this.gl;
    if (gl.isContextLost() || p.layers.length === 0) return null;
    const l0 = p.layers[0];
    if (!l0) return null;

    const pw = Math.max(2, Math.round(p.destW));
    const ph = Math.max(2, Math.round(p.destH));
    if (this.surface.width !== pw || this.surface.height !== ph) {
      this.surface.width = pw;
      this.surface.height = ph;
    }

    gl.viewport(0, 0, pw, ph);
    gl.useProgram(this.program);
    if (this.vao) gl.bindVertexArray(this.vao);

    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.tex0);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, l0.video);
    gl.uniform1i(this.u.uTex0, 0);
    gl.uniform3f(this.u.uLayer0, l0.dx, l0.dy, l0.alpha);
    const [a0x, a0y] = this.fitScale(l0.video, p.contentW, p.contentH);
    gl.uniform2f(this.u.uAspect0, a0x, a0y);

    const l1 = p.layers[1];
    if (l1) {
      gl.activeTexture(gl.TEXTURE1);
      gl.bindTexture(gl.TEXTURE_2D, this.tex1);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, l1.video);
      gl.uniform1i(this.u.uTex1, 1);
      gl.uniform3f(this.u.uLayer1, l1.dx, l1.dy, l1.alpha);
      const [a1x, a1y] = this.fitScale(l1.video, p.contentW, p.contentH);
      gl.uniform2f(this.u.uAspect1, a1x, a1y);
      gl.uniform1i(this.u.uLayerCount, 2);
    } else {
      gl.uniform1i(this.u.uLayerCount, 1);
    }

    const viewW = p.frameW / Math.max(1, p.scale);
    const viewH = p.frameH / Math.max(1, p.scale);
    const uvMinX = (p.focusX - viewW * 0.5) / Math.max(1, p.contentW);
    const uvMinY = (p.focusY - viewH * 0.5) / Math.max(1, p.contentH);
    const uvSpanX = viewW / Math.max(1, p.contentW);
    const uvSpanY = viewH / Math.max(1, p.contentH);
    gl.uniform2f(this.u.uUvMin, uvMinX, uvMinY);
    gl.uniform2f(this.u.uUvSpan, uvSpanX, uvSpanY);
    gl.uniform3f(this.u.uVel, p.velX, p.velY, p.velScale);

    gl.drawArrays(gl.TRIANGLES, 0, 3);
    return this.surface;
  }
}

let sharedBlitter: WebGL2VideoBlitter | null | undefined;

export function blitVideoWebGL2(params: WebGLBlitParams): HTMLCanvasElement | null {
  if (sharedBlitter === undefined) {
    sharedBlitter = WebGL2VideoBlitter.create();
  }
  return sharedBlitter ? sharedBlitter.render(params) : null;
}
