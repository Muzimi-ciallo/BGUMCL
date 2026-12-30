import type { DependencyPlan } from "@/utils/resource-dependencies";

export interface InstalledModFile {
  fileName: string;
  sha1: string | null;
  enabled: boolean;
}

function checkSignal(signal?: AbortSignal) {
  if (signal?.aborted) throw new DOMException("Cancelled", "AbortError");
}

/** Reads only the selected instance. No writes, remote metadata checks or name guesses. */
export async function retrieveInstalledModFiles(
  instanceId: string,
  signal?: AbortSignal
): Promise<InstalledModFile[]> {
  checkSignal(signal);
  const { invoke } = await import("@tauri-apps/api/core");
  const files = await invoke<InstalledModFile[]>(
    "retrieve_installed_mod_files",
    {
      instanceId,
    }
  );
  checkSignal(signal);
  return files;
}

export function enabledInstalledSha1s(
  files: readonly InstalledModFile[]
): ReadonlySet<string> {
  return new Set(
    files.flatMap((file) =>
      file.enabled && file.sha1 && /^[a-f0-9]{40}$/i.test(file.sha1)
        ? [file.sha1.toLowerCase()]
        : []
    )
  );
}

export async function retrieveInstalledSha1s(
  instanceId: string,
  signal?: AbortSignal
): Promise<ReadonlySet<string>> {
  return enabledInstalledSha1s(
    await retrieveInstalledModFiles(instanceId, signal)
  );
}

/** Do not overwrite a user's different version or silently enable a disabled mod. */
export function applyInstalledDependencyFiles(
  plan: DependencyPlan,
  files: readonly InstalledModFile[]
): DependencyPlan {
  const enabled = enabledInstalledSha1s(files);
  const rows = plan.rows.map((row) => {
    if (!row.file || row.status === "unresolved") return row;
    const sha1 = row.file.sha1.toLowerCase();
    if (enabled.has(sha1)) return { ...row, status: "installed" as const };
    // Do not treat an uncertain same-looking project as installed. A disabled
    // exact file or a colliding file name instead requires the user's review.
    const disabled = files.find(
      (file) => !file.enabled && file.sha1?.toLowerCase() === sha1
    );
    const name = row.file.fileName.toLowerCase();
    const collision = files.find((file) => {
      const localName = file.fileName.toLowerCase();
      return localName === name || localName === name + ".disabled";
    });
    if (disabled || collision) {
      return {
        ...row,
        status: "unresolved" as const,
        reason: disabled
          ? "目标实例已有此版本，但文件处于禁用或不被当前加载器识别的状态，请先手动检查。"
          : "目标实例中已有同名文件，但内容不同，请先手动处理，避免覆盖。",
      };
    }
    // No matching enabled SHA-1; do not retain an earlier stale installed mark.
    return { ...row, status: "ready" as const };
  });
  return {
    ...plan,
    rows,
    complete: plan.complete && rows.every((row) => row.status !== "unresolved"),
  };
}

export async function markInstalledDependencies(
  plan: DependencyPlan,
  instanceId: string,
  signal?: AbortSignal
): Promise<DependencyPlan> {
  return applyInstalledDependencyFiles(
    plan,
    await retrieveInstalledModFiles(instanceId, signal)
  );
}
