import { useId, type ReactNode, type Ref } from "react"
import { LogOut } from "lucide-react"
import { Button } from "./ui/button"
import "./panel.css"

type Props = {
  title: string
  icon: string
  subtitle: ReactNode
  status: ReactNode
  tone: "success" | "warning" | "neutral"
  children: ReactNode
  actions: ReactNode
  feedback?: ReactNode
  backgroundTask: string
  quit: () => void
  label: string
  scrollRef?: Ref<HTMLElement>
}

export function PanelShell({
  title,
  icon,
  subtitle,
  status,
  tone,
  children,
  actions,
  feedback,
  backgroundTask,
  quit,
  label,
  scrollRef,
}: Props) {
  const note = useId()
  return (
    <div className="panel">
      <header>
        <img src={icon} width="34" height="34" alt="" />
        <div>
          <h1>{title}</h1>
          <small>{subtitle}</small>
        </div>
        <span className="health" data-tone={tone}>{status}</span>
      </header>
      <main ref={scrollRef} tabIndex={0} aria-label={label}>
        <div className="stack">{children}</div>
      </main>
      <footer>
        <div className="footer-controls">
          {actions && <div className="actions">{actions}</div>}
          <Button className="quit" size="sm" variant="ghost" aria-describedby={note} onClick={quit}>
            <LogOut aria-hidden="true" />
            Quit {title}
          </Button>
        </div>
        <small className="quit-note" id={note}>Quitting won’t stop {backgroundTask}.</small>
        <div className="feedback" role="status">
          {feedback}
        </div>
      </footer>
    </div>
  )
}
