import { useEffect, useLayoutEffect, useRef, useState } from "react"
import { createRoot } from "react-dom/client"
import { FolderOpen, GitFork } from "lucide-react"
import { PanelShell } from "@/components/panel"
import { Button } from "@/components/ui/button"
import { Card } from "@/components/ui/card"
import { Accordion, AccordionItem, AccordionTrigger, AccordionContent } from "@/components/ui/accordion"
import {
  attentionText,
  detailText,
  isNewerRevision,
  repositorySummary,
  statusAnnouncement,
  statusHeading,
} from "../status.mjs"
import brand from "../icon.svg"
import "./mesh.css"

const { invoke, Channel } = window.__TAURI__.core
const initial = { repositories: [], aggregate: "Unavailable", attentionCount: 0 }
function State({ value, neutral }) {
  if (neutral) return <span>{value}</span>
  const success = value === "Verified" || value === "Synchronized"
  const issue = ["Failed", "Blocked", "Partial"].includes(value)
  return (
    <span className={issue ? "warning" : ""}>
      {success && <span aria-hidden="true">✓ </span>}
      {value}
    </span>
  )
}

function Repository({ repo, now, scheduled }) {
  return (
    <Card data-repo={repo.key}>
      <AccordionItem value={repo.key}>
        <AccordionTrigger className="row">
          <span className="summary">
            <GitFork aria-hidden="true" />
            <span className="repo">
              {repo.name}
              <small>{repositorySummary(repo, now, scheduled)}</small>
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
    </Card>
  )
}

function Mesh() {
  const scroll = useRef(null)
  const anchor = useRef(null)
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
      list.dataset.autofocus = "true"
      list.focus({ preventScroll: true })
      return
    }
    const node = saved.node
    if (saved.focused)
      (saved.focused.isConnected ? saved.focused.querySelector("button") : list).focus({
        preventScroll: true,
      })
    if (node?.isConnected) list.scrollTop += node.getBoundingClientRect().top - saved.top
  }, [model])

  useEffect(() => {
    const list = scroll.current
    const panel = list.parentElement
    const regions = [
      panel.querySelector("header"),
      list.firstElementChild,
      panel.querySelector("footer"),
    ]
    let height = 0
    const observer = new ResizeObserver(() => {
      // The stack keeps its intrinsic height when AppKit clamps the scroll viewport.
      const total = Math.ceil(
        regions.reduce((sum, node) => sum + node.getBoundingClientRect().height, 0),
      )
      if (total !== height) {
        height = total
        invoke("fit_status", { contentHeight: total }).catch(() => {
          height = 0
        })
      }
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
      const bounds = list.getBoundingClientRect()
      const focused = document.activeElement?.closest("[data-repo]")
      const surviving = new Set(next.repositories.map((r) => r.key))
      const visible = (el) => {
        if (!el || !surviving.has(el.dataset.repo)) return false
        const rect = el.getBoundingClientRect()
        return rect.bottom > bounds.top && rect.top < bounds.bottom
      }
      const node = visible(focused) ? focused : [...list.querySelectorAll("[data-repo]")].find(visible)
      anchor.current = { reset, focused, node, top: node?.getBoundingClientRect().top }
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
      title="Mesh"
      icon={brand}
      label={label}
      scrollRef={scroll}
      subtitle={heading.source}
      status={heading.summary}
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
      <h2 className="heading">
        {label} <small>{model.repositories.length} total</small>
      </h2>
      {attention && <p className="warning">{attention}</p>}
      {model.repositories.length ? (
        <Accordion type="multiple" value={open} onValueChange={setOpen}>
          {model.repositories.map((repo) => (
            <Repository key={repo.key} repo={repo} now={now} scheduled={model.scheduled} />
          ))}
        </Accordion>
      ) : (
        <p>{heading.empty}</p>
      )}
      {model.scheduled && <small>Reports every 15 minutes</small>}
      <span className="sr-only" role="status">
        {announcement}
      </span>
    </PanelShell>
  )
}

createRoot(document.getElementById("root")).render(<Mesh />)
