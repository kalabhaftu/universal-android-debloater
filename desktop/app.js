const $ = id => document.getElementById(id);
const invoke = (command, args) => window.__TAURI__.core.invoke(command, args);
const request = (kind, args = {}) => invoke("manage", {request: {kind, ...args}});
const choose = kind => invoke("choose", {kind});
const state = {devices: [], apps: [], selected: new Set(), plan: new Map(), apks: [], apkSelection: new Set(), icons: new Map(), busy: false, page: "apps", inspected: null};
const pages = [
  ["apps", "Applications"], ["install", "Install & restore"],
  ["console", "ADB console"], ["wireless", "Wireless ADB"], ["settings", "Settings"]
];
const node = (tag, label, className) => {
  const element = document.createElement(tag);
  if (label != null) element.textContent = label;
  if (className) element.className = className;
  return element;
};
function button(label, action, title = label) {
  const result = node("button", label);
  result.type = "button";
  result.title = title;
  result.setAttribute("aria-label", title);
  result.onclick = action;
  return result;
}
function status(message) {
  $("status").textContent = message;
  $("status").title = message;
}
function showError(error) {
  const message = String(error);
  status(message);
  if (message.toLowerCase().includes("operation cancelled")) return;
  $("error-message").textContent = message;
  $("error-banner").hidden = false;
}
$("dismiss-error").onclick = () => { $("error-banner").hidden = true; };
$("cancel-operation").onclick = async () => {
  try {
    if (await invoke("cancel_operation", {})) {
      $("cancel-operation").disabled = true;
      status("Cancelling operation…");
    } else {
      status("There is no active ADB command to cancel.");
    }
  } catch (error) { showError(error); }
};
function device() { return state.devices.find(d => d.serial === $("devices").value); }
function setBusy(value) {
  state.busy = value;
  $("cancel-operation").hidden = !value;
  $("cancel-operation").disabled = false;
  $("refresh").disabled = value;
  $("devices").disabled = value || !state.devices.length;
  $("users").disabled = value || !state.devices.length;
  updateSelection();
  updateInstall();
  for (const id of ["export", "diagnostics", "logcat", "reboot"]) $(id).disabled = value || !device();
}
async function run(task, message) {
  if (state.busy) return;
  setBusy(true);
  $("error-banner").hidden = true;
  if (message) status(message);
  try { await task(); }
  catch (error) { showError(error); }
  finally { setBusy(false); }
}
function switchPage(page) {
  state.page = page;
  for (const [id, label] of pages) {
    $(id).hidden = id !== page;
    const trigger = $(id + "-nav");
    if (id === page) { trigger.setAttribute("aria-current", "page"); $("heading").textContent = label; }
    else trigger.removeAttribute("aria-current");
  }
  $("details").hidden = page !== "apps" || !state.inspected;
  $("counts").hidden = page !== "apps";
}
function drawIcon(name) {
  const paths = {
    apps:"M4 4h6v6H4z M14 4h6v6h-6z M4 14h6v6H4z M14 14h6v6h-6z",
    install:"M12 3v11m-4-4 4 4 4-4 M4 15v4a1 1 0 0 0 1 1h14a1 1 0 0 0 1-1v-4",
    console:"M5 5h14a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2z M7 9l3 3-3 3m6 0h4",
    wireless:"M3 9a14 14 0 0 1 18 0m-15 4a9 9 0 0 1 12 0m-9 4a4 4 0 0 1 6 0m-3 3h.01",
    settings:"M4 7h5m4 0h7M4 17h9m4 0h3 M9 7a2 2 0 1 0 4 0 2 2 0 1 0-4 0 M13 17a2 2 0 1 0 4 0 2 2 0 1 0-4 0",
    menu:"M4 6h16M4 12h16M4 18h16",
    package:"M12 3l8 4.5v9L12 21l-8-4.5v-9L12 3zm-8 4.5 8 4.5 8-4.5m-8 4.5v9m-4-15.75 8 4.5",
    chevron:"m9 6 6 6-6 6",
    search:"M10.5 4a6.5 6.5 0 1 0 0 13 6.5 6.5 0 1 0 0-13zm5 11.5 4.5 4.5",
    filter:"M4 6h16M7 12h10m-7 6h4",
    uninstall:"M4 7h16M10 11v6m4-6v6M5 7l1 14h12l1-14M9 7V4h6v3"
  };
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  svg.classList.add("icon");
  const path = document.createElementNS(ns, "path");
  path.setAttribute("d", paths[name]);
  svg.append(path);
  return svg;
}
$("collapse").append(drawIcon("menu"));
$("filters-toggle").prepend(drawIcon("filter"));
document.querySelector(".search > span").replaceChildren(drawIcon("search"));
for (const [id, label] of pages) {
  const trigger = button("", () => switchPage(id), label);
  trigger.id = id + "-nav";
  const icon = drawIcon(id);
  trigger.append(icon, node("span", label, "nav-text"));
  $("nav").append(trigger);
}
switchPage("apps");
const shell = document.querySelector(".shell");
const narrow = matchMedia("(max-width: 900px)");
let navigationExpanded = localStorage.getItem("navigation-expanded");
function updateNavigation() {
  const open = navigationExpanded === null ? !narrow.matches : navigationExpanded === "true";
  shell.classList.toggle("expanded", open);
  shell.classList.toggle("collapsed", !open);
  $("collapse").setAttribute("aria-expanded", String(open));
  $("collapse").setAttribute("aria-label", open ? "Collapse navigation" : "Expand navigation");
}
$("collapse").onclick = () => {
  navigationExpanded = String(shell.classList.contains("collapsed"));
  localStorage.setItem("navigation-expanded", navigationExpanded);
  updateNavigation();
};
narrow.addEventListener("change", updateNavigation);
updateNavigation();
const theme = $("theme");
theme.value = localStorage.getItem("theme") || "system";
const colorPreference = matchMedia("(prefers-color-scheme: light)");
let windowsAccent = null;
function applySystemAccent() {
  if (!windowsAccent) return;
  const root = document.documentElement;
  root.style.setProperty("--accent", windowsAccent);
  root.style.setProperty("--primary", windowsAccent);
  const rgb = windowsAccent.match(/[0-9a-f]{2}/gi)?.map(value => parseInt(value, 16));
  if (!rgb || rgb.length < 3) return;
  const linear = rgb.map(value => {
    value /= 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  });
  const luminance = 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2];
  root.style.setProperty("--on-primary", luminance > 0.42 ? "#111" : "#fff");
}
function setTheme() {
  document.documentElement.dataset.theme = theme.value === "system" ? (colorPreference.matches ? "light" : "dark") : theme.value;
  applySystemAccent();
}
theme.onchange = () => { localStorage.setItem("theme", theme.value); setTheme(); };
colorPreference.addEventListener("change", setTheme);
setTheme();

const filters = [
  ["state", "State", ["All", "Enabled", "Disabled", "Uninstalled"]],
  ["type", "Type", ["All", "User", "System"]],
  ["risk", "Safety", ["All", "Recommended", "Advanced", "Expert", "Unsafe", "Unlisted"]],
  ["list", "Package list", ["All", "Aosp", "Carrier", "Google", "Misc", "Oem", "Pending", "Unlisted"]],
  ["staged", "Plan", ["All", "Staged", "Unstaged"]]
];
for (const [id, label, options] of filters) {
  const section = node("label", label + " ");
  const select = node("select");
  select.id = id + "-filter";
  for (const option of options) select.add(new Option(option));
  select.onchange = renderApps;
  section.append(select);
  $("filters").append(section);
}
$("filters-toggle").onclick = () => {
  $("filters").hidden = !$("filters").hidden;
  $("filters-toggle").setAttribute("aria-expanded", String(!$("filters").hidden));
};
let searchTimer;
$("search").oninput = () => { clearTimeout(searchTimer); searchTimer = setTimeout(renderApps, 70); };
function matches() {
  const query = $("search").value.trim().toLowerCase();
  const values = filters.map(([id]) => $(id + "-filter").value.toLowerCase());
  const fields = ["state", "type", "risk", "list"];
  return state.apps.filter(app =>
    (!query || app.name.toLowerCase().includes(query) || app.package.toLowerCase().includes(query)) &&
    fields.every((key, index) => values[index] === "all" || app[key].toLowerCase() === values[index]) &&
    (values[4] === "all" || state.plan.has(app.package) === (values[4] === "staged")));
}
let visible = [];
let sortDirection = 1;
const names = new Intl.Collator(undefined, {numeric:true, sensitivity:"base"});
$("sort-name").onclick = () => {
  sortDirection *= -1;
  $("sort-name").querySelector("span").textContent = sortDirection > 0 ? "↑" : "↓";
  $("app-sort").setAttribute("aria-sort", sortDirection > 0 ? "ascending" : "descending");
  renderApps();
};
let iconObserver;
function renderApps() {
  visible = matches().sort((a, b) => sortDirection * names.compare(a.name,b.name));
  iconObserver?.disconnect();
  const serial = device()?.serial;
  iconObserver = new IntersectionObserver(entries => {
    for (const entry of entries) {
      if (!entry.isIntersecting) continue;
      iconObserver.unobserve(entry.target);
      const name = entry.target.dataset.package;
      const key = serial + "/" + name;
      if (!state.icons.has(key)) {
        state.icons.set(key, request("icon", {package: name}).catch(() => null));
      }
      state.icons.get(key).then(src => {
        if (!src || !entry.target.isConnected) return;
        const image = node("img"); image.src = src; image.alt = "";
        entry.target.replaceChildren(image);
      });
    }
  }, {root: $("app-rows").closest(".table-scroll")});
  const fragment = document.createDocumentFragment();
  for (const app of visible) {
    const row = node("tr");
    row.dataset.package = app.package;
    row.classList.toggle("inspected", state.inspected === app.package);
    const checkCell = node("td", null, "check");
    const check = node("input"); check.type = "checkbox";
    check.setAttribute("aria-label", "Select " + app.name);
    check.onchange = () => { if (check.checked) state.selected.add(app.package); else state.selected.delete(app.package); updateSelection(); };
    checkCell.append(check);
    const appCell = node("td");
    const wrap = node("div", null, "app-cell");
    const icon = node("span", null, "app-icon"); icon.dataset.package = app.package; icon.setAttribute("aria-hidden", "true"); icon.append(drawIcon("package"));
    const appText = node("div", null, "app-text");
    const label = node("span", app.name, "name"); label.title = app.name;
    const packageId = node("span", app.package, "package"); packageId.title = app.package;
    appText.append(label, packageId);
    wrap.append(icon, appText); appCell.append(wrap);
    row.classList.add("inspectable");
    row.onclick = event => {
      if (!event.target.closest("button, input, label, a, select")) inspect(app);
    };
    const details = node("td", null, "open-col");
    const inspectButton = button("", () => inspect(app), "Inspect " + app.name);
    inspectButton.append(drawIcon("chevron"));
    details.append(inspectButton);
    const safety = node("td", state.plan.has(app.package) ? "Staged" : app.risk, "risk-value"); safety.title = app.risk;
    row.append(checkCell, appCell, node("td", app.state, "state-value"), safety, details);
    fragment.append(row);
    if (app.hasIcon) iconObserver.observe(icon);
  }
  $("app-rows").replaceChildren(fragment);
  $("app-empty").hidden = Boolean(visible.length);
  $("app-empty").textContent = device() ? "No apps match the current filters." : "Connect an Android device with USB debugging enabled.";
  updateSelection();
}
function updateSelection() {
  const selectedVisible = visible.filter(app => state.selected.has(app.package)).length;
  const all = $("select-all");
  all.checked = visible.length > 0 && selectedVisible === visible.length;
  all.indeterminate = selectedVisible > 0 && selectedVisible < visible.length;
  all.disabled = visible.length === 0;
  for (const row of $("app-rows").rows) {
    const selected = state.selected.has(row.dataset.package);
    row.dataset.selected = String(selected);
    row.cells[0].firstChild.checked = selected;
  }
  $("counts").textContent = `${visible.length} shown / ${state.apps.length} apps · ${state.selected.size} selected · ${visible.length - selectedVisible} unselected here`;
  $("counts").title = $("counts").textContent;
  $("backup").disabled = state.busy || !device() || !state.selected.size;
  const uninstallable = state.apps.filter(app => state.selected.has(app.package) && app.state !== "Uninstalled");
  const alreadyUninstalled = state.selected.size - uninstallable.length;
  $("uninstall-selected").textContent = `Uninstall selected (${uninstallable.length})`;
  $("uninstall-selected").title = alreadyUninstalled
    ? `${uninstallable.length} selected apps can be uninstalled; ${alreadyUninstalled} already uninstalled will be skipped.`
    : `Uninstall ${uninstallable.length} selected apps`;
  $("uninstall-selected").disabled = state.busy || !device() || !uninstallable.length;
  $("stage").disabled = state.busy || !state.selected.size;
  $("review").disabled = state.busy || !state.plan.size;
  $("review").textContent = `Review (${state.plan.size})`;
}
$("select-all").onchange = () => {
  for (const app of visible) {
    if ($("select-all").checked) state.selected.add(app.package);
    else state.selected.delete(app.package);
  }
  updateSelection();
};

function closeDetails() {
  state.inspected = null;
  document.querySelectorAll("#app-rows .inspected").forEach(row => row.classList.remove("inspected"));
  $("details").hidden = true;
}
async function inventory({reset = false} = {}) {
  const active = device();
  if (reset) { state.selected.clear(); state.plan.clear(); state.icons.clear(); }
  closeDetails();
  const user = Number($("users").value);
  const inventory = active ? await request("inventory", {serial: active.serial, user}) : {apps:[],users:[0]};
  state.apps = inventory.apps;
  if (active) {
    active.users = inventory.users;
    setUsers(user);
  }
  const present = new Set(state.apps.map(app => app.package));
  for (const name of state.selected) if (!present.has(name)) state.selected.delete(name);
  for (const name of state.plan.keys()) if (!present.has(name)) state.plan.delete(name);
  renderApps();
  if (active) {
    invoke("enrich_apps", {serial: active.serial}).then(metadata => {
      if (!metadata || device()?.serial !== active.serial) return;
      const scroll = $("app-rows").closest(".table-scroll");
      const offset = scroll.scrollTop;
      for (const app of state.apps) {
        const entry = metadata[app.package];
        if (entry) Object.assign(app, entry);
      }
      renderApps();
      scroll.scrollTop = offset;
    }).catch(error => { if (device()?.serial === active.serial) console.warn("App metadata unavailable", error); });
  }
}
function setUsers(previous) {
  const users = device()?.users || [0];
  $("devices").title = device() ? device().model + " · " + device().serial : "No device connected";
  $("users").replaceChildren(...users.map(id => new Option("User " + id, id)));
  if (users.includes(Number(previous))) $("users").value = previous;
}
async function refresh() {
  const old = $("devices").value;
  const user = $("users").value;
  state.devices = await request("discover");
  $("devices").querySelectorAll("option").forEach(option => option.remove());
  $("devices").append(...state.devices.map(d => {
    const duplicate = state.devices.some(other => other !== d && other.model === d.model);
    const label = duplicate ? d.model + " · " + d.serial.slice(-5) : d.model;
    const option = new Option(label, d.serial);
    option.title = d.model + " · " + d.serial;
    return option;
  }));
  if (state.devices.some(d => d.serial === old)) $("devices").value = old;
  if (!state.devices.length) $("devices").add(new Option("No device connected", ""));
  setUsers($("devices").value === old ? user : undefined);
  if (device()) status("Connected to " + device().model + " · Loading applications…");
  await inventory({reset: $("devices").value !== old});
  status(device() ? "Connected to " + device().model : "No Android device connected.");
}
$("refresh").onclick = () => run(refresh, "Looking for devices…");
$("devices").onchange = () => run(async () => { setUsers(); await inventory({reset:true}); status("Device loaded."); }, "Loading applications…");
$("users").onchange = () => run(async () => { await inventory({reset:true}); status("Android user loaded."); }, "Loading applications…");
async function inspect(app) {
  state.inspected = app.package;
  document.querySelectorAll("#app-rows tr").forEach(row => row.classList.toggle("inspected", row.dataset.package === app.package));
  const pane = $("details");
  pane.hidden = false;
  const head = node("header");
  head.append(node("h2", app.name), button("×", closeDetails, "Close app details"));
  const fields = node("dl");
  const field = (label, value) => fields.append(node("dt", label), node("dd", value));
  field("Package", app.package); field("State", app.state); field("Safety", app.risk);
  const actions = node("div", null, "button-group");
  for (const [op, label] of [["uninstall","Uninstall app"],["stop","Force stop"],["clear","Clear data"],["restore","Restore"],["backup","Back up APKs"]]) {
    const actionButton = button(label, () => op === "backup" ? backup([app.package]) : confirmApply([{package:app.package, operation:op}], op === "uninstall" ? "Uninstall" : "Apply"));
    if (op === "uninstall") actionButton.disabled = state.busy || !device() || app.state === "Uninstalled";
    actions.append(actionButton);
  }
  pane.replaceChildren(head, fields, actions);
  const loading = node("p", "Loading device details…", "hint"); pane.append(loading);
  try {
    const details = await request("details", {package: app.package});
    if (state.inspected !== app.package || !fields.isConnected) return;
    if (details.version) field("Version", details.version);
    if (details.sdk) field("Android SDK", details.sdk);
    if (details.permissions?.length) field("Requested permissions", details.permissions.join("\n"));
    if (details.description) field("Package notes", details.description);
    if (details.paths.length) field("APK paths", details.paths.join("\n"));
  } catch (error) { if (fields.isConnected) field("Device details", String(error)); }
  finally { loading.remove(); }
}
const operationLabels = {uninstall:"Uninstall",disable:"Disable",enable:"Enable",restore:"Restore",stop:"Force stop",clear:"Clear data"};
function dialog(title, body, confirm) {
  const modal = $("dialog");
  $("dialog-content").replaceChildren(node("h2", title), ...body);
  $("dialog-ok").textContent = confirm;
  modal.returnValue = "";
  return new Promise(resolve => {
    modal.addEventListener("close", () => resolve(modal.returnValue === "ok"), {once:true});
    modal.showModal();
  });
}
$("stage").onclick = async () => {
  const select = node("select");
  for (const [value, label] of Object.entries(operationLabels)) select.add(new Option(label, value));
  select.add(new Option("Remove from plan", ""));
  const label = node("label", "Action for " + state.selected.size + " selected apps ");
  label.append(select);
  if (!await dialog("Stage package action", [label], "Update plan")) return;
  for (const name of state.selected) {
    if (select.value) state.plan.set(name, select.value); else state.plan.delete(name);
  }
  renderApps();
};
function formatResults(results) {
  return results.map(item => {
    const result = item.result;
    return item.name + (item.user == null ? "" : " / user " + item.user) + "\n" + (result.Err ? "Failed: " + result.Err : (result.Ok || "Completed"));
  }).join("\n\n");
}
async function confirmApply(actions, confirmLabel = "Apply", note = "") {
  const list = node("ul");
  const scope = $("all-users").checked ? "Apply to every supported Android user." : "Apply to Android user " + $("users").value + ".";
  for (const action of actions) {
    const app = state.apps.find(row => row.package === action.package);
    list.append(node("li", operationLabels[action.operation ?? action.action] + " · " + (app?.name || action.package) + " · " + (app?.risk || "Unlisted")));
  }
  const content = [node("p", scope)];
  if (note) content.push(node("p", note, "hint"));
  content.push(list);
  if (!await dialog("Review package actions", content, confirmLabel)) return;
  await run(async () => {
    const results = await request("apply", {actions:actions.map(item => ({package:item.package,action:item.operation ?? item.action})), expert:$("expert").checked, all_users:$("all-users").checked});
    for (const action of actions) if (results.some(result => result.name === action.package) &&
        results.filter(result => result.name === action.package).every(result => !result.result.Err)) state.plan.delete(action.package);
    $("output").textContent = formatResults(results);
    await inventory();
    const failures = results.filter(result => result.result.Err).length;
    status(failures ? `${failures} actions failed. See ADB console for details.` : `${results.length} package actions completed.`);
  }, "Applying reviewed actions…");
}
$("uninstall-selected").onclick = () => {
  const apps = state.apps.filter(app => state.selected.has(app.package) && app.state !== "Uninstalled");
  const skipped = state.selected.size - apps.length;
  if (!apps.length) return;
  const note = skipped ? `${skipped} selected app${skipped === 1 ? " is" : "s are"} already uninstalled and will be skipped.` : "";
  confirmApply(apps.map(app => ({package:app.package, operation:"uninstall"})), `Uninstall ${apps.length}`, note);
};
$("review").onclick = () => confirmApply([...state.plan].map(([packageId, operation]) => ({package:packageId, action:operation})));
function backup(packages) {
  return run(async () => {
    const [directory] = await choose("folder");
    if (directory) status(await request("backup", {packages, directory}));
  }, "Choose where to save the APK backup.");
}
$("backup").onclick = () => backup([...state.selected]);

function renderInstall() {
  const fragment = document.createDocumentFragment();
  state.apks.forEach((apk, index) => {
    const tr = node("tr");
    const td = node("td", null, "check");
    const check = node("input"); check.type = "checkbox"; check.checked = state.apkSelection.has(index);
    check.setAttribute("aria-label", "Select " + apk.label);
    check.onchange = () => { if (check.checked) state.apkSelection.add(index); else state.apkSelection.delete(index); updateInstall(); };
    td.append(check);
    const name = node("td");
    const title = node("span", apk.label, "name"); title.title = apk.label;
    const size = (apk.size_bytes / 1048576).toLocaleString(undefined, {maximumFractionDigits:1});
    const id = node("span", apk.package_id + " · " + size + " MB", "package"); id.title = apk.apk_paths.join("\n");
    name.append(title,id);
    const version = node("td", apk.version_name || apk.version_code || "—"); version.title = version.textContent;
    const count = node("td"); count.append(button(String(apk.apk_paths.length), () => {
      const files = node("ul");
      for (const path of apk.apk_paths) files.append(node("li", path));
      const meta = node("p", "SDK " + (apk.min_sdk || "—") + " minimum · " + (apk.target_sdk || "—") + " target");
      dialog(apk.label, [meta, files, node("p", apk.permissions.join(", "))], "Done");
    }, "Inspect " + apk.label + " APK files"));
    tr.append(td,name,version,count);
    fragment.append(tr);
  });
  $("apk-rows").replaceChildren(fragment);
  $("apk-empty").hidden = Boolean(state.apks.length);
  updateInstall();
}
function updateInstall() {
  const count = state.apkSelection.size;
  $("apk-all").disabled = !state.apks.length;
  $("apk-all").checked = Boolean(count && count === state.apks.length);
  $("apk-all").indeterminate = Boolean(count && count < state.apks.length);
  for (const [index, row] of [...$("apk-rows").rows].entries()) row.cells[0].firstChild.checked = state.apkSelection.has(index);
  $("install-selected").disabled = state.busy || !device() || !count;
  $("install-selected").textContent = `Install selected (${count})`;
}
$("apk-all").onchange = () => {
  state.apkSelection = new Set($("apk-all").checked ? state.apks.map((_, i) => i) : []);
  updateInstall();
};
function scan(kind) {
  return run(async () => {
    const paths = await choose(kind);
    if (!paths.length) return;
    status("Scanning APK files and split sets…");
    state.apks = await request("scan", {paths});
    state.apkSelection = new Set(state.apks.map((_, i) => i));
    renderInstall();
    status(`${state.apks.length} apps found · ${state.apks.filter(apk => apk.apk_paths.length > 1).length} split sets.`);
  });
}
$("apk-files").onclick = () => scan("apks");
$("apk-folder").onclick = () => scan("folder");
$("install-selected").onclick = () => run(async () => {
  const {results, cancelled, total} = await request("install", {indices:[...state.apkSelection], options:{
    grant_permissions:$("grant").checked, skip_if_installed_same_or_newer:$("skip").checked
  }});
  $("output").textContent = formatResults(results);
  if (!cancelled) await inventory();
  const failed = results.filter(result => result.result.Err).length;
  const count = prefix => results.filter(result => result.result.Ok?.startsWith(prefix)).length;
  status(`${count("Installed")} installed · ${count("Updated")} updated · ${count("Skipped")} skipped · ${count("Reinstalled")} reinstalled · ${failed} failed`);
  if (cancelled) status($("status").textContent + ` · ${total - results.length} interrupted or not started`);
  if (!$("close-dialog").open) await dialog(cancelled ? "Installation cancelled" : "Installation results", [node("p", $("status").textContent), node("pre", formatResults(results), "results")], "Done");
}, "Installing selected APK sets…");

function appendLog(text) {
  const output = $("output");
  const atEnd = output.scrollHeight - output.scrollTop - output.clientHeight < 24;
  output.textContent = (output.textContent + (output.textContent ? "\n\n" : "") + text).slice(-200000);
  if (atEnd) output.scrollTop = output.scrollHeight;
}
$("terminal").onsubmit = event => {
  event.preventDefault();
  const command = $("command").value.trim();
  if (!command) return;
  run(async () => { appendLog("$ " + command); appendLog(await request("console", {command})); status("Command finished."); }, "Running ADB command…");
};
$("clear-log").onclick = () => { $("output").textContent = ""; };
$("diagnostics").onclick = () => run(async () => { appendLog(await request("device", {operation:"diagnostics"})); status("Diagnostics updated."); }, "Reading diagnostics…");
let logActive = false;
let logRead = false;
$("logcat").onclick = () => run(async () => {
  await request("logcat", {enabled:!logActive});
  logActive = !logActive;
  $("logcat").setAttribute("aria-pressed", String(logActive));
  $("logcat").textContent = logActive ? "Stop logcat" : "Start logcat";
  status(logActive ? "Logcat started." : "Logcat stopped.");
});
setInterval(async () => {
  if (!logActive || logRead || state.busy || state.page !== "console") return;
  logRead = true;
  try {
    const lines = await request("read_log");
    const output = $("output");
    const atEnd = output.scrollHeight - output.scrollTop - output.clientHeight < 24;
    output.textContent = lines.join("\n");
    if (atEnd) output.scrollTop = output.scrollHeight;
  } catch (error) { status(String(error)); }
  finally { logRead = false; }
}, 900);
$("wireless-form").onsubmit = event => {
  event.preventDefault();
  run(async () => {
    const message = await request("wireless", {operation:event.submitter.value, address:$("address").value.trim(), code:$("pair-code").value.trim()});
    await refresh();
    status(message);
  }, "Contacting Android device…");
};
$("export").onclick = () => run(async () => {
  const [path] = await choose("csv");
  if (path) status("Exported " + await request("export", {path}) + " installed apps.");
});
$("import-plan").onclick = () => run(async () => {
  const [path] = await choose("open_plan");
  if (!path) return;
  stageImported(await request("read_plan", {path}));
});
function stageImported(actions) {
  let added = 0;
  for (const action of actions) {
    action.operation = ({reinstall:"restore",forceStop:"stop",clearData:"clear"})[action.action] || action.action;
    if (state.apps.some(app => app.package === action.package) && Object.hasOwn(operationLabels,action.operation)) {
      state.plan.set(action.package,action.operation); added++;
    }
  }
  renderApps();
  status(`${added} actions imported · ${actions.length - added} skipped.`);
}
$("import-url").onclick = async () => {
  const input = node("input");
  input.type = "url";
  input.placeholder = "https://example.org/debloat.json";
  const label = node("label", "List URL ");
  label.append(input);
  if (!await dialog("Import debloat list", [label], "Import")) return;
  run(async () => stageImported(await request("fetch_plan", {url:input.value.trim()})), "Downloading list…");
};
$("export-plan").onclick = () => run(async () => {
  const [path] = await choose("save_plan");
  if (!path) return;
  await request("write_plan", {path, actions:[...state.plan].map(([packageId,operation]) => ({package:packageId,action:operation}))});
  status("Action plan saved.");
});
$("restart").onclick = () => run(async () => { await request("device",{operation:"restart"}); await refresh(); }, "Restarting ADB…");
$("reboot").onclick = async () => {
  if (await dialog("Reboot Android device?", [node("p", device()?.model)], "Reboot")) {
    run(async () => { await request("device",{operation:"reboot"}); status("Reboot requested."); });
  }
};
renderApps();
renderInstall();
if (window.__TAURI__) {
  invoke("system_accent", {}).then(color => {
    if (color) { windowsAccent = color; applySystemAccent(); }
  }).catch(() => {});
  window.__TAURI__.event?.listen("operation-close-requested", () => {
    const dialog = $("close-dialog");
    if (dialog.open) return;
    dialog.returnValue = "";
    dialog.addEventListener("close", () => {
      if (dialog.returnValue === "stop") invoke("cancel_and_close", {}).catch(showError);
    }, {once:true});
    dialog.showModal();
  }).catch(showError);
  window.__TAURI__.event?.listen("operation-error", event => showError(event.payload)).catch(showError);
  window.__TAURI__.event?.listen("operation-progress", event => {
    if (state.busy) status(event.payload);
  }).catch(() => {});
  run(refresh, "Looking for Android devices…");
}

$("backup-state").onclick = () => run(async () => {
  const [path] = await choose("save_plan");
  if (!path) return;
  await request("write_state", {path});
  status("Saved package states for the selected user.");
});
$("restore-state").onclick = () => run(async () => {
  const [path] = await choose("open_plan");
  if (!path) return;
  const actions = await request("read_state", {path});
  for (const action of actions) state.plan.set(action.package, action.action);
  switchPage("apps");
  renderApps();
  status(actions.length + " state changes staged. Review before applying.");
});
function showAdbPath(path) {
  $("adb-path").textContent = path === "adb" ? "Automatic · system PATH" : path;
  $("adb-path").title = $("adb-path").textContent;
}
$("choose-adb").onclick = () => run(async () => {
  const [path] = await choose("adb");
  if (path) {
    showAdbPath(await request("set_adb_path", {path}));
    await refresh();
  }
});
$("auto-adb").onclick = () => run(async () => {
  showAdbPath(await request("set_adb_path", {path:null}));
  await refresh();
});
if (window.__TAURI__) request("adb_path").then(path => { if (path) showAdbPath(path); }).catch(() => {});
