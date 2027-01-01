import { useEffect, useId, useLayoutEffect, useRef, useState } from "react"
import { createRoot } from "react-dom/client"
import { CircleAlert, FolderOpen, GitFork } from "lucide-react"
import { PanelShell } from "@/components/panel"
import { Button } from "@/components/ui/button"
import { Card } from "@/components/ui/card"
import { Accordion, AccordionItem, AccordionTrigger, AccordionContent } from "@/components/ui/accordion"
import {
  attentionText,
  detailText,
  isNewerRevision,
  repositoryDetails,
  statusAnnouncement,
  statusHeading,
} from "../status.mjs"
import brand from "../../../../docs/assets/icon.svg"
import "./mesh.css"

const { invoke, Channel } = window.__TAURI__.core
const initial = { repositories: [], aggregate: "Unavailable", attentionCount: 0 }
function State({ value, neutral }) {
  if (neutral) return <span>{value}</span>
  const success = value === "Verified" || value === "Synchronized"
  const issue = ["Failed", "Blocked", "Partial", "Unverified"].includes(value)
  return (
    <span className={issue ? "warning" : ""}>
      {success && <span aria-hidden="true">✓ </span>}
      {value}
    </span>
  )
}

function Repository({ repo, now, scheduled }) {
  const { summary, timing } = repositoryDetails(repo, now, scheduled)
  return (
    <AccordionItem value={repo.key} data-repo={repo.key}>
      <AccordionTrigger className="row">
        <span className="summary">
          <GitFork aria-hidden="true" />
          <span className="repo">
            <strong>{repo.name}</strong>
            <small>
              {summary}
              {timing && (
                <>
                  <span className="repo-timing-separator">{scheduled ? " · " : " | "}</span>
                  <span className="repo-timing">{timing}</span>
                </>
              )}
            </small>
          </span>
          <State value={repo.state} neutral={repo.stale} />
        </span>
      </AccordionTrigger>
      <AccordionContent className="details">
        {repo.destinations.map((dest) => (
          <div className="destination" key={dest.key}>
            <div className="summary">
              <strong>{dest.name}</strong>
              <State value={dest.outcome} neutral={!dest.enabled || dest.stale || dest.lastResult} />
            </div>
            {detailText(dest, now, scheduled)}
          </div>
        ))}
        {!repo.enabledCount && <p>No enabled destinations</p>}
      </AccordionContent>
    </AccordionItem>
  )
}

function Mesh() {
  const scroll = useRef(null)
  const anchor = useRef(null)
  const repositoryHeading = useId()
  const [model, setModel] = useState(initial)
  const [open, setOpen] = useState([])
  const [announcement, announce] = useState("")
  const [config, setConfig] = useState("hidden")
  const [now, setNow] = useState(Date.now)

  useLayoutEffect(() => {
    const list = scroll.current
    const saved = anchor.current
    anchor.current = null
    if (!saved) return
    if (saved.reset) {
      list.scrollTop = 0
      list.parentElement.scrollTop = 0
      list.dataset.autofocus = "true"
      list.focus({ preventScroll: true })
      return
    }
    const node = saved.node
    if (saved.focused && document.activeElement !== saved.focused) {
      (saved.focused.isConnected ? saved.focused : list).focus({ preventScroll: true })
    }
    if (node?.isConnected) {
      const scroller = list.scrollHeight > list.clientHeight ? list : list.parentElement
      scroller.scrollTop += node.getBoundingClientRect().top - saved.top
    }
  }, [model])

  useEffect(() => {
    const list = scroll.current
    const panel = list.parentElement
    const regions = [
      panel.querySelector("header"),
      list.firstElementChild,
      panel.querySelector("footer"),
    ]
    let fittedHeight = 0
    let measuredHeight = 0
    let fitting = false
    function fit() {
      if (fitting || measuredHeight === fittedHeight) return
      const contentHeight = measuredHeight
      fitting = true
      invoke("fit_status", { contentHeight })
        .then(() => { fittedHeight = contentHeight })
        .catch(() => {})
        .finally(() => {
          fitting = false
          if (measuredHeight !== contentHeight) fit()
        })
    }
    const observer = new ResizeObserver(() => {
      // The stack keeps its intrinsic height when AppKit clamps the scroll viewport.
      measuredHeight = Math.ceil(
        regions.reduce((sum, node) => sum + node.getBoundingClientRect().height, 0),
      )
      fit()
    })
    for (const region of regions) observer.observe(region)
    let revision = null
    let previous = null
    const channel = new Channel()
    channel.onmessage = (event) => {
      if (!event || !["status", "opened"].includes(event.type)) return
      const reset = event.type === "opened"
      if (!isNewerRevision(event.revision, revision) && !(reset && event.revision === revision)) return
      const next = event.model
      const listBounds = list.getBoundingClientRect()
      const panelBounds = panel.getBoundingClientRect()
      const top = Math.max(listBounds.top, panelBounds.top)
      const bottom = Math.min(listBounds.bottom, panelBounds.bottom)
      const active = document.activeElement
      const focused = active?.closest("[data-repo]")
      const surviving = new Set(next.repositories.map((r) => r.key))
      const visible = (el) => {
        if (!el || !surviving.has(el.dataset.repo)) return false
        const rect = el.getBoundingClientRect()
        return rect.bottom > top && rect.top < bottom
      }
      const rows = [...list.querySelectorAll("[data-repo]")]
      let target = focused
      if (focused && !surviving.has(focused.dataset.repo)) {
        const index = rows.indexOf(focused)
        target = null
        for (let distance = 1; distance < rows.length && !target; distance++) {
          target = [rows[index + distance], rows[index - distance]]
            .find(row => row && surviving.has(row.dataset.repo))
        }
      }
      const node = visible(target) ? target : rows.find(visible)
      anchor.current = {
        reset, node, top: node?.getBoundingClientRect().top,
        focused: focused && (target?.querySelector("button") ?? list),
      }
      const known = new Set(previous?.repositories.map((r) => r.key))
      setOpen((current) =>
        next.repositories
          .filter((r) => (reset || !known.has(r.key) ? r.defaultOpen : current.includes(r.key)))
          .map((r) => r.key),
      )
      const message = statusAnnouncement(next, previous)
      if (message) announce(message)
      previous = next
      revision = event.revision
      setNow(Date.now())
      setModel(next)
    }
    invoke("subscribe_status", { channel }).catch(() => announce("Status unavailable"))
    invoke("config_availability")
      .then(setConfig)
      .catch(() => {})
    const clearAutofocus = () => delete list.dataset.autofocus
    list.addEventListener("blur", clearAutofocus)
    const escape = (e) => {
      clearAutofocus()
      if (e.key === "Escape" && !e.repeat) {
        e.preventDefault()
        void invoke("dismiss_status")
      }
    }
    const tick = () => {
      if (!document.hidden) setNow(Date.now())
    }
    const timer = setInterval(tick, 60000)
    document.addEventListener("visibilitychange", tick)
    document.addEventListener("keydown", escape)
    return () => {
      observer.disconnect()
      list.removeEventListener("blur", clearAutofocus)
      clearInterval(timer)
      document.removeEventListener("visibilitychange", tick)
      document.removeEventListener("keydown", escape)
    }
  }, [])

  const heading = statusHeading(model)
  const attention = attentionText(model)
  const label = model.repositories.some((repo) => repo.backup) ? "Sources" : "Repositories"
  return (
    <PanelShell
      title="mesh"
      icon={brand}
      label={label}
      scrollRef={scroll}
      subtitle={heading.source}
      status={heading.summary}
      tone={heading.tone}
      quit={() => invoke("quit_mesh")}
      backgroundTask={model.scheduled ? "scheduled syncs" : "syncing"}
      actions={
        config !== "hidden" && (
          <Button
            size="sm"
            disabled={config !== "available"}
            aria-label="Reveal Config in Finder"
            onClick={() => invoke("reveal_config").catch(() => setConfig("unavailable"))}
          >
            <FolderOpen aria-hidden="true" />
            Reveal Config
          </Button>
        )
      }
      feedback={config === "unavailable" && "Config unavailable. Relaunch the preview to check again."}
    >
      <Card className="repositories" role="region" aria-labelledby={repositoryHeading}>
        <div className="heading">
          <h2 id={repositoryHeading}>{label}</h2>
          <small>{model.repositories.length} total</small>
        </div>
        {attention && (
          <p className="repositories-note warning">
            <CircleAlert aria-hidden="true" />
            {attention}
          </p>
        )}
        {model.repositories.length ? (
          <Accordion multiple value={open} onValueChange={setOpen}>
            {model.repositories.map((repo) => (
              <Repository key={repo.key} repo={repo} now={now} scheduled={model.scheduled} />
            ))}
          </Accordion>
        ) : (
          <p className="repositories-note">{heading.empty}</p>
        )}
      </Card>
      {model.scheduled && <small>Reports every 15 minutes</small>}
      <span className="sr-only" role="status">
        {announcement}
      </span>
    </PanelShell>
  )
}

createRoot(document.getElementById("root")).render(<Mesh />)
