export type Bytes = Uint8Array | ArrayBuffer | ArrayBufferView;
export type Format = "jpeg" | "png" | "webp";
export type Encoder = "jpegli" | "mozfast" | "mozsmall";

export class OximgError extends Error {}

/** Loads the module: default `dist/oximg.wasm` next to the package entry. */
export function init(source?: string | URL | Response | BufferSource | WebAssembly.Module): Promise<void>;
export function initSync(source: BufferSource | WebAssembly.Module): void;

export interface DecodeOptions {
  /** RGBA (default) or RGB pixels. */
  formatAsRGBA?: boolean;
  /** Return a Uint8Array even where Buffer exists. */
  useTArray?: boolean;
  /** Refuse larger sources before decoding. Default 100; the decoder's own ceiling is 64. */
  maxResolutionInMP?: number;
  /** Refuse sources whose decode is estimated (from the frame header) to need more. Default 512. */
  maxMemoryUsageInMB?: number;
}
export interface RawImage<T = Uint8Array> {
  width: number;
  height: number;
  data: T;
}
/** A JPEG to pixels; EXIF orientation applied. `data` is a Buffer under Node unless `useTArray`. */
export function decode(jpegData: Bytes, opts?: DecodeOptions): RawImage<Uint8Array>;

/** RGBA or RGB pixels to a JPEG (alpha dropped). Quality as in jpeg-js: 0 or unset is 50, clamped to 1..100. */
export function encode(
  imgData: { data: Bytes; width: number; height: number },
  quality?: number,
  opts?: { encoder?: Encoder },
): RawImage<Uint8Array>;

export interface TransformOptions {
  /** Bounding box; 0 = unbounded. The image is never enlarged. */
  width?: number;
  height?: number;
  /** Output format; default the source's (GIF becomes WebP). */
  format?: Format;
  /** 0 = oximg's default. */
  quality?: number;
}
export function transform(src: Bytes, opts?: TransformOptions): { data: Uint8Array; format: Format; type: string };

export function probe(src: Bytes): { format: Format | "avif" | "gif"; width: number; height: number };

/** Drops the instance so its memory can be reclaimed; the next call makes a new one. */
export function dispose(): void;
/** Linear memory the current instance holds, in bytes (0 if none). */
export function memoryUsage(): number;

declare const _default: {
  init: typeof init;
  initSync: typeof initSync;
  decode: typeof decode;
  encode: typeof encode;
  transform: typeof transform;
  probe: typeof probe;
  dispose: typeof dispose;
  memoryUsage: typeof memoryUsage;
  OximgError: typeof OximgError;
};
export default _default;
