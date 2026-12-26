import { tabs, type Tab } from "laztty";

const FOREGROUND = "#e6e8eb";
const SELECTED_FILL = "#e6e8eb1a";
const SELECTED_BORDER = "#e6e8eb24";
const HOVER_FILL = "#e6e8eb0d";
const IDLE_TEXT = "#b8bfcb";
const STATUS_OK = "#8edbb4";
const STATUS_PAUSED = "#f9e2af";
const STATUS_ERROR = "#f38ba8";

type StatusColor = typeof STATUS_OK | typeof STATUS_PAUSED | typeof STATUS_ERROR;

function basename(path: string): string {
  const trimmed = String(path || "").replace(/[\\/]+$/, "");
  const parts = trimmed.split(/[\\/]/);
  return parts[parts.length - 1] || "";
}

function programName(program: string): string {
  const name = basename(program);
  const dot = name.lastIndexOf(".");
  return (dot > 0 ? name.slice(0, dot) : name).toLowerCase();
}

function baseTitle(tab: Tab): string {
  if (tab.sshHost && tab.status) return `${tab.sshHost} · ${tab.status}`;
  if (tab.sshHost) return tab.sshHost;
  if (tab.status) return tab.status;
  const directory = basename(tab.cwd);
  const program = programName(tab.program);
  if (!program) return directory;
  return `${program} · ${directory}`;
}

function tabTitle(tab: Tab, list: readonly Tab[]): string {
  const title = baseTitle(tab);
  const duplicates = list.filter((other) => baseTitle(other) === title).length;
  return duplicates > 1 ? `${tab.index + 1} · ${title}` : title;
}

function statusColor(tab: Tab): StatusColor | undefined {
  if (tab.progress) {
    if (tab.progress.state === "error") return STATUS_ERROR;
    if (tab.progress.state === "paused") return STATUS_PAUSED;
    return STATUS_OK;
  }
  if (!tab.status) return undefined;
  const lower = tab.status.toLowerCase();
  if (lower.includes("error") || lower.includes("fail")) return STATUS_ERROR;
  if (lower.includes("block") || lower.includes("pause") || lower.includes("wait")) {
    return STATUS_PAUSED;
  }
  return STATUS_OK;
}

interface TabRowProps {
  tab: Tab;
  list: readonly Tab[];
}

function TabRow({ tab, list }: TabRowProps) {
  const color = statusColor(tab);
  const fill = tab.active ? SELECTED_FILL : undefined;
  return (
    <row
      key={tab.id}
      scrollIntoView={tab.active}
      w="full"
      h={32}
      px={10}
      gap={8}
      radius={8}
      align="center"
      fill={fill}
      hover={tab.active ? undefined : HOVER_FILL}
      press={tab.active ? undefined : SELECTED_FILL}
      border={tab.active ? SELECTED_BORDER : undefined}
      borderWidth={1}
      onPress={() => tab.activate()}
    >
      <box w={14} h={11} border={FOREGROUND} borderWidth={1.25} radius={2} opacity={tab.active ? 1 : 0.6} />
      <text
        grow={1}
        size={12}
        color={tab.active ? FOREGROUND : IDLE_TEXT}
        truncate
      >
        {tabTitle(tab, list)}
      </text>
      {color ? <box w={6} h={6} radius={3} fill={color} opacity={tab.active ? 0.95 : 0.75} /> : null}
    </row>
  );
}

export function TabList() {
  const all = tabs.list();
  return (
    <col w="full" h="full" gap={4} scrollY>
      {all.map((tab) => (
        <TabRow key={tab.id} tab={tab} list={all} />
      ))}
    </col>
  );
}

export function DefaultSidebar() {
  return (
    <col w="full" h="full" pad={10}>
      <TabList />
    </col>
  );
}
