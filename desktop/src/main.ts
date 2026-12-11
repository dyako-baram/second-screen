import { invoke, isTauri } from "@tauri-apps/api/core";
import "./style.css";

interface HostStatus {
  running: boolean;
  processId: number | null;
  wifiMode: boolean;
  clientConnected: boolean;
  recentLog: string[];
  message: string;
  tlsFingerprint: string;
  pairingCode: string;
}

const startButton = document.querySelector<HTMLButtonElement>("#startButton")!;
const statusPill = document.querySelector<HTMLDivElement>("#statusPill")!;
const footerLight = document.querySelector<HTMLSpanElement>("#footerLight")!;
const hostMessage = document.querySelector<HTMLSpanElement>("#hostMessage")!;
const hostLog = document.querySelector<HTMLPreElement>("#hostLog")!;
const connectionText = document.querySelector<HTMLSpanElement>("#connectionText")!;
const connectionState = document.querySelector<HTMLDivElement>("#connectionState")!;
const wifiMode = document.querySelector<HTMLInputElement>("#wifiMode")!;
const maxWidth = document.querySelector<HTMLInputElement>("#maxWidth")!;
const maxHeight = document.querySelector<HTMLInputElement>("#maxHeight")!;
const fps = document.querySelector<HTMLSelectElement>("#fps")!;
const bitrateMbps = document.querySelector<HTMLInputElement>("#bitrateMbps")!;
const tlsFingerprint = document.querySelector<HTMLElement>("#tlsFingerprint")!;
const pairingCode = document.querySelector<HTMLElement>("#pairingCode")!;
const rotatePairingCode = document.querySelector<HTMLButtonElement>("#rotatePairingCode")!;

let lastStatus: HostStatus = {
  running: false,
  processId: null,
  wifiMode: false,
  clientConnected: false,
  recentLog: [],
  message: "Ready to start the Mac capture host.",
  tlsFingerprint: "",
  pairingCode: "",
};
let busy = false;

function showStatus(status: HostStatus): void {
  lastStatus = status;
  const running = status.running;
  statusPill.classList.toggle("online", running);
  statusPill.querySelector("span")!.textContent = running ? "Host running" : "Host stopped";
  footerLight.classList.toggle("online", running);
  connectionState.classList.toggle("online", running && status.clientConnected);
  connectionText.textContent = running
    ? status.clientConnected
      ? "Tablet video stream connected."
      : status.wifiMode
        ? "Discoverable on this Wi-Fi network · waiting for tablet."
        : "Host is ready; waiting for an ADB reverse connection."
    : "Start the host to make it discoverable.";
  const latestFpsLine = [...status.recentLog]
    .reverse()
    .find((line) => line.includes("measured_fps="));
  const latestFps = latestFpsLine?.match(/measured_fps=([\d.]+)/)?.[1];
  const latestHostError = [...status.recentLog]
    .reverse()
    .find((line) =>
      !line.startsWith("input client ended") &&
      /failed|permission|error:|macOS capture client ended|could not|unavailable/i.test(line),
    );
  hostMessage.textContent = latestHostError
    ? latestHostError
    : running && latestFps
      ? `Capture ${latestFps} fps · ${status.message}`
      : status.message;
  hostLog.textContent = status.recentLog.slice(-8).join("\n");
  tlsFingerprint.textContent = status.tlsFingerprint || "Unavailable";
  pairingCode.textContent = status.pairingCode || "Unavailable";
  startButton.querySelector("span:last-child")!.textContent = running ? "Stop mirroring" : "Start mirroring";
  startButton.querySelector(".button-icon")!.textContent = running ? "■" : "▶";
  startButton.classList.toggle("stop", running);
  wifiMode.disabled = running;
  maxWidth.disabled = running;
  maxHeight.disabled = running;
  fps.disabled = running;
  bitrateMbps.disabled = running;
  rotatePairingCode.disabled = running;
}

async function refreshStatus(): Promise<void> {
  try {
    showStatus(await invoke<HostStatus>("host_status"));
  } catch (error) {
    hostMessage.textContent = String(error);
  }
}

startButton.addEventListener("click", async () => {
  if (busy) return;
  busy = true;
  startButton.disabled = true;
  try {
    if (lastStatus.running) {
      showStatus(await invoke<HostStatus>("stop_host"));
    } else {
      const width = Number(maxWidth.value);
      const height = Number(maxHeight.value);
      const bitrate = Math.round(Number(bitrateMbps.value) * 1_000_000);
      showStatus(await invoke<HostStatus>("start_host", {
        wifiMode: wifiMode.checked,
        maxWidth: width,
        maxHeight: height,
        fps: Number(fps.value),
        bitrate,
      }));
      window.setTimeout(refreshStatus, 500);
    }
  } catch (error) {
    hostMessage.textContent = String(error);
  } finally {
    busy = false;
    startButton.disabled = false;
  }
});

rotatePairingCode.addEventListener("click", async () => {
  if (busy || lastStatus.running) return;
  busy = true;
  rotatePairingCode.disabled = true;
  try {
    showStatus(await invoke<HostStatus>("rotate_pairing_code"));
  } catch (error) {
    hostMessage.textContent = String(error);
  } finally {
    busy = false;
    rotatePairingCode.disabled = lastStatus.running;
  }
});

if (isTauri()) {
  void refreshStatus();
  window.setInterval(refreshStatus, 2_500);
} else {
  statusPill.querySelector("span")!.textContent = "Preview only";
  hostMessage.textContent = "Open the desktop app to control the Mac capture host.";
  connectionText.textContent = "Controls activate inside the desktop app.";
  startButton.disabled = true;
  rotatePairingCode.disabled = true;
}
