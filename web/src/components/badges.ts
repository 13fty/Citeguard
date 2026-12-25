import type { CriticVerdict, TaskStatus } from "../types";

export function statusBadgeClass(status: TaskStatus): string {
  switch (status) {
    case "COMPLETED":
      return "badge badge-green";
    case "RUNNING":
      return "badge badge-blue";
    case "PENDING":
      return "badge badge-amber";
    case "FAILED":
      return "badge badge-red";
    case "CANCELLED":
      return "badge badge-gray";
  }
}

export function criticBadgeClass(verdict: CriticVerdict["verdict"]): string {
  switch (verdict) {
    case "PASS":
      return "badge badge-green";
    case "PASS_WITH_NOTES":
      return "badge badge-amber";
    case "REJECT":
      return "badge badge-red";
  }
}
