export interface Size {
  width: number;
  height: number;
}

/** How the picture sits behind the crop frame. Independent of the frame's on-screen size. */
export interface CropState {
  /** Clockwise quarter turns in degrees, applied before the flip. */
  rotation: number;
  flipped: boolean;
  /** 1 = the picture just covers the frame. */
  zoom: number;
  /** Point of the turned picture shown at the frame's center, 0..1 on each axis. */
  centerX: number;
  centerY: number;
}

export const INITIAL_CROP: CropState = {
  rotation: 0,
  flipped: false,
  zoom: 1,
  centerX: 0.5,
  centerY: 0.5,
};

export const MAX_CROP_ZOOM = 5;
const MAX_OUTPUT_WIDTH = 2560;
const JPEG_QUALITY = 0.9;

const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));

/** Where to draw the picture inside a frame of the given size. */
export function cropLayout(crop: CropState, image: Size, frame: Size) {
  const sideways = crop.rotation % 180 !== 0;
  const turned = sideways ? { width: image.height, height: image.width } : image;
  const scale =
    Math.max(frame.width / turned.width, frame.height / turned.height) * crop.zoom;
  return {
    scale,
    turnedWidth: turned.width * scale,
    turnedHeight: turned.height * scale,
    offsetX: (0.5 - crop.centerX) * turned.width * scale,
    offsetY: (0.5 - crop.centerY) * turned.height * scale,
  };
}

/** Keep the zoom in range and the frame fully covered by the picture. */
export function clampCrop(crop: CropState, image: Size, frame: Size): CropState {
  const zoom = clamp(crop.zoom, 1, MAX_CROP_ZOOM);
  const { turnedWidth, turnedHeight } = cropLayout({ ...crop, zoom }, image, frame);
  const halfX = Math.min(0.5, frame.width / 2 / turnedWidth);
  const halfY = Math.min(0.5, frame.height / 2 / turnedHeight);
  return {
    ...crop,
    zoom,
    centerX: clamp(crop.centerX, halfX, 1 - halfX),
    centerY: clamp(crop.centerY, halfY, 1 - halfY),
  };
}

export function panCrop(
  crop: CropState,
  dx: number,
  dy: number,
  image: Size,
  frame: Size
): CropState {
  const { turnedWidth, turnedHeight } = cropLayout(crop, image, frame);
  return clampCrop(
    {
      ...crop,
      centerX: crop.centerX - dx / turnedWidth,
      centerY: crop.centerY - dy / turnedHeight,
    },
    image,
    frame
  );
}

/** Turn what is on screen a quarter clockwise. */
export function rotateCrop(crop: CropState): CropState {
  return {
    ...crop,
    // Under a flip the picture turns the other way round.
    rotation: (crop.rotation + (crop.flipped ? 270 : 90)) % 360,
    centerX: 1 - crop.centerY,
    centerY: crop.centerX,
  };
}

/** Mirror what is on screen left to right. */
export function flipCrop(crop: CropState): CropState {
  return { ...crop, flipped: !crop.flipped, centerX: 1 - crop.centerX };
}

/** Size of the saved picture: the pixels inside the frame, never enlarged. */
export function cropOutputSize(crop: CropState, image: Size, frame: Size): Size {
  const { scale } = cropLayout(crop, image, frame);
  const width = Math.max(1, Math.round(Math.min(MAX_OUTPUT_WIDTH, frame.width / scale)));
  return { width, height: Math.max(1, Math.round((width * frame.height) / frame.width)) };
}

export async function renderCrop(
  crop: CropState,
  image: HTMLImageElement,
  frame: Size,
  fill: string
): Promise<Uint8Array> {
  const natural = { width: image.naturalWidth, height: image.naturalHeight };
  const output = cropOutputSize(crop, natural, frame);
  const layout = cropLayout(crop, natural, output);

  const canvas = document.createElement('canvas');
  canvas.width = output.width;
  canvas.height = output.height;
  const ctx = canvas.getContext('2d');
  if (!ctx) throw new Error('处理图片失败');
  ctx.fillStyle = fill;
  ctx.fillRect(0, 0, output.width, output.height);
  ctx.imageSmoothingQuality = 'high';
  ctx.translate(output.width / 2 + layout.offsetX, output.height / 2 + layout.offsetY);
  ctx.scale(crop.flipped ? -1 : 1, 1);
  ctx.rotate((crop.rotation * Math.PI) / 180);
  const width = natural.width * layout.scale;
  const height = natural.height * layout.scale;
  ctx.drawImage(image, -width / 2, -height / 2, width, height);

  const blob = await new Promise<Blob | null>((resolve) =>
    canvas.toBlob(resolve, 'image/jpeg', JPEG_QUALITY)
  );
  if (!blob) throw new Error('处理图片失败');
  return new Uint8Array(await blob.arrayBuffer());
}
