import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export interface DesktopBootstrap {
  desktop_mode: boolean;
  api_base_url: string;
  api_token: string | null;
  initial_folder: string | null;
}

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export async function getDesktopBootstrap(): Promise<DesktopBootstrap> {
  if (!isTauriRuntime()) {
    return {
      desktop_mode: false,
      api_base_url: "",
      api_token: null,
      initial_folder: null,
    };
  }
  return invoke<DesktopBootstrap>("get_bootstrap");
}

export async function pickFolderNative(): Promise<string | null> {
  if (!isTauriRuntime()) {
    return null;
  }
  return invoke<string | null>("pick_folder");
}

export async function revealInFinder(path: string): Promise<void> {
  if (!isTauriRuntime()) {
    return;
  }
  await invoke<void>("reveal_in_finder", { path });
}

export function subscribeNativeFolderDrop(
  onDropFolder: (folderPath: string) => void,
  onHoverChange: (hovering: boolean) => void,
): () => void {
  if (!isTauriRuntime()) {
    return () => {};
  }

  let disposed = false;
  const unlisteners: Array<() => void> = [];

  void (async () => {
    try {
      const u1 = await listen<string>("ratm://folder-drop", (event) => {
        onHoverChange(false);
        if (event.payload && typeof event.payload === "string") {
          onDropFolder(event.payload);
        }
      });
      if (disposed) {
        u1();
      } else {
        unlisteners.push(u1);
      }

      const u2 = await listen<boolean>("ratm://folder-drag-hover", (event) => {
        onHoverChange(Boolean(event.payload));
      });
      if (disposed) {
        u2();
      } else {
        unlisteners.push(u2);
      }
    } catch {
      // Gracefully ignore outside full Tauri event runtime
    }
  })();

  return () => {
    disposed = true;
    for (const unlisten of unlisteners) {
      unlisten();
    }
  };
}
