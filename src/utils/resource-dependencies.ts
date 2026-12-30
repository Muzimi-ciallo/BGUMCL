import type { ModLoaderType } from "@/enums/instance";
import type { OtherResourceSource } from "@/enums/resource";
import type {
  OtherResourceDependency,
  OtherResourceFileInfo,
  OtherResourceInfo,
  OtherResourceVersionPack,
} from "@/models/resource";

export interface DependencyPlanRow {
  resourceId: string;
  resource?: OtherResourceInfo;
  file?: OtherResourceFileInfo;
  status: "ready" | "installed" | "unresolved";
  reason?: string;
  requiredBy: string[];
}
export interface DependencyPlan {
  // Postorder; a shared project is listed only once. Excludes the selected root mod.
  rows: DependencyPlanRow[];
  complete: boolean;
}
export interface DependencyPlanOptions {
  resource: OtherResourceInfo;
  file: OtherResourceFileInfo;
  gameVersion: string;
  loader: ModLoaderType | "All";
  source: OtherResourceSource;
  installedSha1?: ReadonlySet<string>;
  signal?: AbortSignal;
}
export interface DependencyProvider {
  packs: (id: string, pin?: string) => Promise<OtherResourceVersionPack[]>;
  project: (id: string) => Promise<OtherResourceInfo>;
}
const LIMIT = 256;

function checkSignal(signal?: AbortSignal) {
  if (signal?.aborted) throw new DOMException("Cancelled", "AbortError");
}
function message(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}
function memo<T>(
  cache: Map<string, Promise<T>>,
  key: string,
  get: () => Promise<T>
) {
  const saved = cache.get(key);
  if (saved) return saved;
  const value = Promise.resolve().then(get);
  cache.set(key, value);
  return value;
}
function matchesLoader(file: OtherResourceFileInfo, loader: string) {
  const names = file.loaders?.length ? file.loaders : [file.loader];
  return names.some((name) => name?.toLowerCase() === loader.toLowerCase());
}
function fileIsInstallable(file: OtherResourceFileInfo) {
  try {
    return (
      /^https?:$/.test(new URL(file.downloadUrl).protocol) &&
      /^[a-fA-F0-9]{40}$/.test(file.sha1) &&
      /^[^/\\:\x00-\x1f]+\.jar$/i.test(file.fileName) &&
      !/[-._](?:sources?|javadoc|dev)(?:[-._][^.]+)?\.jar$/i.test(file.fileName)
    );
  } catch {
    return false;
  }
}
function rank(type: string) {
  return (
    ({ release: 3, beta: 2, alpha: 1 } as Record<string, number>)[
      type.toLowerCase()
    ] ?? 0
  );
}
// Never select another MC patch, loader, or fixed version. Prefer an already installed compatible
// file, then a stable release, then the most recently published compatible version.
function selectFile(
  id: string,
  packs: OtherResourceVersionPack[],
  opt: DependencyPlanOptions,
  pin?: string
) {
  const files = packs
    .filter((p) => p.name === opt.gameVersion)
    .flatMap((p) => p.items)
    .filter(
      (f) =>
        f.resourceId === id &&
        matchesLoader(f, opt.loader) &&
        (!pin || f.versionId === pin)
    );
  if (!files.length)
    throw Error(
      "没有匹配 " +
        opt.gameVersion +
        " / " +
        opt.loader +
        (pin ? " / 指定版本 " + pin : "") +
        " 的文件"
    );
  const groups = new Map<string, OtherResourceFileInfo[]>();
  for (const f of files) {
    // Every current provider reports a version ID; do not conflate unrelated releases by name.
    if (!f.versionId) continue;
    const list = groups.get(f.versionId) ?? [];
    if (!list.some((x) => x.sha1 === f.sha1 && x.fileName === f.fileName))
      list.push(f);
    groups.set(f.versionId, list);
  }
  const candidates: OtherResourceFileInfo[] = [];
  let ambiguous = false;
  for (const list of groups.values()) {
    const primary = list.filter((f) => f.primary);
    const choices = (primary.length ? primary : list).filter(fileIsInstallable);
    if (choices.length === 1) candidates.push(choices[0]);
    // Multiple unmarked jar variants aren't interchangeable.
    else if (choices.length > 1) ambiguous = true;
  }
  if (!candidates.length)
    throw Error(
      ambiguous
        ? "同一版本包含多个主文件，无法自动选择"
        : "没有可校验的主模组 JAR（需要下载地址和 SHA-1）"
    );
  candidates.sort(
    (a, b) =>
      Number(!!opt.installedSha1?.has(b.sha1.toLowerCase())) -
        Number(!!opt.installedSha1?.has(a.sha1.toLowerCase())) ||
      rank(b.releaseType) - rank(a.releaseType) ||
      (Date.parse(b.fileDate) || 0) - (Date.parse(a.fileDate) || 0) ||
      (a.versionId ?? "").localeCompare(b.versionId ?? "")
  );
  return candidates[0];
}
async function serviceProvider(
  opt: DependencyPlanOptions
): Promise<DependencyProvider> {
  const { ResourceService } = await import("@/services/resource");
  const { OtherResourceType } = await import("@/enums/resource");
  return {
    packs: async (id, pin) => {
      const r = await ResourceService.fetchResourceVersionPacks(
        id,
        opt.loader,
        [opt.gameVersion],
        opt.source,
        OtherResourceType.Mod,
        pin
      );
      if (r.status !== "success") throw Error(r.details || r.message);
      return r.data;
    },
    project: async (id) => {
      const r = await ResourceService.fetchRemoteResourceById(opt.source, id);
      if (r.status !== "success") throw Error(r.details || r.message);
      return r.data;
    },
  };
}
type Pins = Map<string, Set<string>>;
function pinSignature(pins: Pins) {
  return JSON.stringify(
    [...pins]
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([k, v]) => [k, [...v].sort()])
  );
}
interface Node {
  id: string;
  parents: Set<string>;
  children: Set<string>;
  file?: OtherResourceFileInfo;
  reason?: string;
}

export async function resolveRequiredDependencies(
  opt: DependencyPlanOptions,
  provider?: DependencyProvider
): Promise<DependencyPlan> {
  checkSignal(opt.signal);
  const root = opt.file.resourceId || opt.resource.id || "";
  const direct = opt.file.dependencies.filter((d) => d.relation === "required");
  if (!direct.length) return { rows: [], complete: true };
  const blocked = (reason: string): DependencyPlan => ({
    complete: false,
    rows: [{ resourceId: root, requiredBy: [], reason, status: "unresolved" }],
  });
  if (
    !root ||
    !opt.gameVersion?.trim() ||
    opt.gameVersion === "All" ||
    !opt.loader ||
    opt.loader === "All" ||
    opt.loader === "Unknown"
  )
    return blocked("请先选择确切的 Minecraft 版本和模组加载器");
  if (!matchesLoader(opt.file, opt.loader))
    return blocked("所选主模组文件与目标加载器不匹配");
  const api = provider ?? (await serviceProvider(opt));
  const packCache = new Map<string, Promise<OtherResourceVersionPack[]>>();
  const getPacks = (id: string, pin?: string) =>
    memo(
      packCache,
      JSON.stringify(pin ? ["version", pin] : ["project", id]),
      () => api.packs(id, pin)
    );
  let previousPins: Pins = new Map();
  const signatures = new Set<string>();
  // Rebuild reachable nodes after discovering a pin in a different branch. Throwing away each
  // superseded graph ensures dependencies unique to an abandoned version can never enter the queue.
  for (let round = 0; round < 24; round++) {
    checkSignal(opt.signal);
    const signature = pinSignature(previousPins);
    if (signatures.has(signature))
      return blocked("不同版本互相要求不一致，无法生成稳定的下载清单");
    signatures.add(signature);
    const pins: Pins = new Map();
    const nodes = new Map<string, Node>();
    const pending: Node[] = [];
    function node(id: string) {
      const existing = nodes.get(id);
      if (existing) return existing;
      if (nodes.size > LIMIT) throw Error("前置数量超过安全上限，未进行下载");
      const n: Node = { id, parents: new Set(), children: new Set() };
      nodes.set(id, n);
      pending.push(n);
      return n;
    }
    async function addEdge(
      parent: Node,
      dep: OtherResourceDependency,
      index: number
    ) {
      const pin = dep.versionId?.trim();
      let id = dep.resourceId?.trim();
      let error: string | undefined;
      if (!id && pin) {
        try {
          const packs = await getPacks("", pin);
          const ids = new Set(
            packs
              .flatMap((p) =>
                p.items
                  .filter((f) => f.versionId === pin)
                  .map((f) => f.resourceId)
              )
              .filter(Boolean)
          );
          if (ids.size !== 1) throw Error("指定版本没有唯一的项目标识");
          id = [...ids][0];
        } catch (e) {
          error = "无法读取指定版本 " + pin + "：" + message(e);
        }
      }
      if (!id) {
        id = pin
          ? "(version:" + pin + ")"
          : "(" + parent.id + ":" + (dep.fileName || index + 1) + ")";
        error ??= "发布者未提供可自动下载的前置项目 ID 或版本 ID";
      }
      const n = node(id);
      if (error) n.reason = error;
      n.parents.add(parent.id);
      parent.children.add(id);
      if (pin) {
        const p = pins.get(id) ?? new Set<string>();
        p.add(pin);
        pins.set(id, p);
      }
    }
    const r = node(root);
    r.file = opt.file;
    try {
      // FIFO keeps sibling parents ahead of deep dependencies. Cached network requests survive
      // pin reconciliation rounds; each project is visited only once in each reachable graph.
      for (let i = 0; i < pending.length; i++) {
        checkSignal(opt.signal);
        const n = pending[i];
        const p = previousPins.get(n.id) ?? pins.get(n.id);
        if (p && p.size > 1)
          n.reason = "不同前置要求互不兼容的固定版本：" + [...p].join("、");
        const fixed = p?.size === 1 ? [...p][0] : undefined;
        if (n.id === root && fixed && fixed !== opt.file.versionId)
          n.reason = "某个前置要求主模组的另一个固定版本：" + fixed;
        if (n.id !== root && !n.reason) {
          try {
            n.file = selectFile(n.id, await getPacks(n.id, fixed), opt, fixed);
            if (opt.installedSha1?.size) {
              // A different known version already in mods may conflict. Never add a second copy
              // to the folder or silently replace the user's existing file to satisfy a pin.
              const candidates = (await getPacks(n.id))
                .filter((p) => p.name === opt.gameVersion)
                .flatMap((p) => p.items)
                .filter(
                  (f) => f.resourceId === n.id && matchesLoader(f, opt.loader)
                );
              if (
                candidates.some(
                  (f) =>
                    f.sha1 &&
                    f.sha1.toLowerCase() !== n.file!.sha1.toLowerCase() &&
                    opt.installedSha1!.has(f.sha1.toLowerCase())
                )
              )
                throw Error("实例中已有此项目的其他版本，请处理版本冲突后重试");
            }
          } catch (e) {
            n.reason = message(e);
          }
        }
        if (!n.file || (n.reason && n.id !== root)) continue;
        const deps = n.file.dependencies;
        for (let j = 0; j < deps.length; j++) {
          if (deps[j].relation !== "required") continue;
          checkSignal(opt.signal);
          await addEdge(n, deps[j], j);
        }
      }
    } catch (e) {
      checkSignal(opt.signal);
      return blocked(message(e));
    }
    if (signature !== pinSignature(pins)) {
      previousPins = pins;
      continue;
    }
    const visited = new Set<string>();
    const rows: DependencyPlanRow[] = [];
    function visit(n: Node) {
      if (visited.has(n.id)) return;
      visited.add(n.id);
      for (const id of n.children) visit(nodes.get(id)!);
      if (n.id === root && !n.reason) return;
      rows.push({
        resourceId: n.id,
        requiredBy: [...n.parents],
        file: n.reason ? undefined : n.file,
        reason: n.reason,
        status:
          n.reason || !n.file
            ? "unresolved"
            : opt.installedSha1?.has(n.file.sha1.toLowerCase())
              ? "installed"
              : "ready",
      });
    }
    visit(r);
    // Project metadata is fetched only for the final closure (also supplies localized file names).
    for (let i = 0; i < rows.length; i += 6) {
      checkSignal(opt.signal);
      await Promise.all(
        rows.slice(i, i + 6).map(async (row) => {
          if (row.resourceId.startsWith("(") || row.resourceId === root) return;
          try {
            row.resource = await api.project(row.resourceId);
            if (row.resource.type !== "mod")
              throw Error("目标不是 Mod，不能自动放入 mods 文件夹");
          } catch (e) {
            row.status = "unresolved";
            row.file = undefined;
            row.reason ??= message(e);
          }
        })
      );
    }
    checkSignal(opt.signal);
    return { rows, complete: rows.every((row) => row.status !== "unresolved") };
  }
  return blocked("依赖版本多次发生变化，已停止以免混装");
}

/** The bulk action may queue only a complete plan; an empty array means every dependency is already present. */
export function requiredDependencyBatch(
  plan?: DependencyPlan | null
): DependencyPlanRow[] | null {
  if (
    !plan?.complete ||
    plan.rows.some((row) => row.status === "unresolved" || !row.file)
  )
    return null;
  return plan.rows.filter((row) => row.status === "ready");
}
