"use strict";
const byId = id => document.getElementById(id);
let token = "", csrf = "", timer;
const keys = Array.from({length:3}, () => Array.from(crypto.getRandomValues(new Uint8Array(16)), x => x.toString(16).padStart(2, "0")).join(""));
const ms = us => (us / 1000).toFixed(1);
const show = text => {
  const status = byId("status");
  if (status.textContent !== text) status.textContent = text;
};
async function post(path, keepalive = false) {
  const r = await fetch(path, {method:"POST", credentials:"omit", keepalive,
    headers:{"Authorization":"Bearer " + token, "X-CSRF":csrf, "Idempotency-Key":keys[path.endsWith("/2") ? 1 : path.endsWith("/3") ? 2 : 0]}});
  if (!r.ok) throw new Error("Request refused or expired. Check the local terminal.");
  return r.json();
}
function display(data) {
  const {phase, workers, cleaned} = data;
  show(phase === "capacity" ? "Stopped for host capacity. Check pressure, RAM and disk in the terminal." :
       phase === "blocked" ? "Stopped. Inspect the terminal and verify cleanup." :
       cleaned ? "Trial " + phase + " · cleanup verified" : "Session · " + phase);
  if (data.capacity) {
    const c = data.capacity;
    const reasons = {
      ram: "Wait for at least 1606 MiB of available RAM.",
      swap: "Wait for at least 4096 MiB of free swap.",
      pressure: "Wait for full memory pressure avg10 below 1%.",
      disk: "The preset needs at least 2006 MiB free on /var/tmp."
    };
    byId("capacity").textContent = c.available_mib === undefined
      ? reasons[c.reason] || "Host capacity unavailable. Check RAM, swap, disk and pressure."
      : (c.slots ? "Ready for one trial · " : "No free slots · ") + c.available_mib + " MiB available · Memory pressure " + c.full_avg10 + "%";
    byId("run").disabled = byId("preset").disabled || !c.slots;
  }
  if (data.parent_us !== undefined) {
    byId("results").hidden = false;
    byId("times").textContent = "Parent ready " + ms(data.parent_us) + " ms · Snapshot " +
      ms(data.snapshot_us) + " ms" + (cleaned ? " · Total " + ms(data.elapsed_us) + " ms" : "");
    const body = document.querySelector("tbody");
    body.replaceChildren();
    for (const w of workers) {
      const tr = body.insertRow();
      const fields = [w.job, w.instance, ms(w.fork_api_us), ms(w.ready_us), ms(w.result_us), w.counter];
      fields.forEach((value, index) => {
        const cell = tr.insertCell();
        cell.dataset.label = document.querySelectorAll("th")[index].textContent;
        cell.textContent = value;
      });
    }
  }
}
async function poll() {
  try {
    const data = await post("/status");
    if (!csrf) return;
    display(data);
    if (data.phase === "waiting") await post("/run/rust/" + (data.workers.length + 1));
    if (csrf) timer = setTimeout(poll, 300);
  } catch (e) { show(e.message); }
}
byId("claim").onclick = async () => {
  byId("claim").disabled = true;
  token = byId("code").value.trim();
  byId("code").value = "";
  try {
    const auth = await post("/claim");
    token = auth.session;
    csrf = auth.csrf;
    byId("login").hidden = true;
    byId("controls").hidden = false;
    byId("preset").focus();
    poll();
  } catch (e) { show(e.message); byId("claim").disabled = false; }
};
byId("run").onclick = async () => {
  byId("run").disabled = true;
  byId("preset").disabled = true;
  try { const data = await post("/run/" + byId("preset").value); if (csrf) display(data); } catch (e) { show(e.message); }
};
async function stop() {
  if (!csrf) return;
  clearTimeout(timer);
  const request = post("/stop", true);
  csrf = token = "";
  byId("controls").hidden = true;
  try { await request; show("Stopping. Verify cleanup in your terminal."); }
  catch (e) { show(e.message); }
}
byId("stop").onclick = stop;
window.addEventListener("pagehide", stop);
