import { CanvasTexture, NearestFilter, LinearMipmapLinearFilter, SRGBColorSpace } from "three";
import { invoke } from "@tauri-apps/api/core";
import { convertFileSrc } from "@tauri-apps/api/core";
import { log } from "../utils/logger";
import i18n from "../i18n";

export interface BlockState {
  name: string;
  properties: Record<string, string>;
}

export interface SchematicResources {
  texture: CanvasTexture;
  atlasUrl: string;
  atlasWidth: number;
  atlasHeight: number;
  resourceBase: string;
  getBlockIconRect: (blockName: string) => [number, number, number, number] | null;
}

type ModelEntry = { parent?: string; textures?: Record<string, string> };
type TextureLayout = Record<string, [number, number, number, number]>;

const ICON_TEXTURE_PRIORITY = ["all", "side", "top", "texture", "bottom", "end", "north", "particle"];

function resolveIconTexture(
  modelKey: string,
  modelIndex: Record<string, ModelEntry>,
  seen: Set<string>,
): string | null {
  if (seen.has(modelKey)) return null;
  seen.add(modelKey);
  const model = modelIndex[modelKey];
  if (!model) return null;
  if (model.textures) {
    for (const key of ICON_TEXTURE_PRIORITY) {
      if (model.textures[key]) return model.textures[key];
    }
    const vals = Object.values(model.textures);
    if (vals.length) return vals[0];
  }
  if (model.parent) {
    const parentKey = model.parent.replace("minecraft:", "");
    return resolveIconTexture(parentKey, modelIndex, seen);
  }
  return null;
}

async function resolveResourceBase(): Promise<string> {
  const cachePath = await invoke<string>("schematic_extract_resources");
  return convertFileSrc(cachePath);
}

export async function loadSchematicResources(): Promise<SchematicResources> {
  const resourceBase = await resolveResourceBase();
  log("[schematic] resourceBase:", resourceBase);
  const atlasUrl = `${resourceBase}/texture-atlas.png`;
  const [res, modelRes, layoutRes] = await Promise.all([
    fetch(atlasUrl),
    fetch(`${resourceBase}/block-model-index.json`),
    fetch(`${resourceBase}/texture-layout.json`),
  ]);
  log("[schematic] fetch status:", { atlas: res.status, model: modelRes.status, layout: layoutRes.status });
  if (!res.ok) throw new Error(i18n.global.t("toolbox.schematicAtlasFail"));
  const blob = await res.blob();
  const bitmap = await createImageBitmap(blob);
  const canvas = document.createElement("canvas");
  canvas.width = bitmap.width;
  canvas.height = bitmap.height;
  const ctx = canvas.getContext("2d")!;
  ctx.drawImage(bitmap, 0, 0);
  bitmap.close();

  const texture = new CanvasTexture(canvas);
  // 图集按"行 0 = 图像顶部"直接上传，UV 的 v 也按同一方向增长（见
  // schematicMeshWorker 里 textureUvs 的注释）。这里千万不能再开 flipY ——
  // 那会把整个世界上下颠倒，花草和农作物的贴图最先露馅。
  texture.flipY = false;
  texture.magFilter = NearestFilter;
  texture.minFilter = LinearMipmapLinearFilter;
  texture.generateMipmaps = true;
  texture.colorSpace = SRGBColorSpace;
  texture.needsUpdate = true;

  const modelIndex = modelRes.ok ? await modelRes.json() as Record<string, ModelEntry> : {};
  const textureLayout = layoutRes.ok ? await layoutRes.json() as TextureLayout : {};
  const atlasWidth = canvas.width;
  const atlasHeight = canvas.height;
  log("[schematic] atlas:", atlasWidth, "x", atlasHeight, "| models:", Object.keys(modelIndex).length, "| textures:", Object.keys(textureLayout).length);
  log("[schematic] sample texture keys:", Object.keys(textureLayout).slice(0, 5));

  // 防呆：1.13+ 才是 block/xxx 这种扁平化命名。旧格式（blocks/anvil_base）两边
  // 键名对不上，所有方块会退化到图集左上角一个像素，看起来就是一坨同色块。
  if (!Object.keys(textureLayout).some((k) => k.startsWith("block/"))) {
    throw new Error(
      "客户端资源格式不匹配（需要 1.13 及以上的版本），已提取的资源无法用于投影预览",
    );
  }

  try {
    const dbgRes = await fetch(`${resourceBase}/_debug.json`);
    if (dbgRes.ok) log("[schematic] debug:", await dbgRes.json());
  } catch { /* ignore */ }

  function getBlockIconRect(blockName: string): [number, number, number, number] | null {
    const shortName = blockName.replace("minecraft:", "");
    const modelKey = shortName.startsWith("block/") ? shortName : `block/${shortName}`;
    const texName = resolveIconTexture(modelKey, modelIndex, new Set());
    if (!texName) return null;
    const layoutKey = texName.replace("minecraft:", "");
    const rect = textureLayout[layoutKey];
    if (!rect) return null;
    return rect;
  }

  return { texture, atlasUrl, atlasWidth, atlasHeight, resourceBase, getBlockIconRect };
}
