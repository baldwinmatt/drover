# Drover

Drover tracks a developer’s coding-agent work and the results it produces.

## Language

**Project**  
A durable grouping for related development work.

**Workstream**  
A unit of activity within one project, such as a feature or investigation. A workstream can contain multiple agent runs.

**Agent run**  
Drover's durable record of an agent launched or adopted into a workstream. A run can continue across verified resumes.

**Priority**  
An owner-set rank (now, next, later, parked) on a workstream or project that orders the attention queue. Items below next stay out of the queue.

**Slug**  
A short, editable, readable reference for a project or workstream, separate from its friendly name and its permanent identity.

**Agent kind**  
An owner-chosen role for an agent run (review, research, implementation, grilling, design, or none) that derives its default name.

**Workflow**  
A project-scoped template for starting agent runs with reusable instructions and optional launch defaults.

**Attention queue**  
The owner's view of items awaiting a response or acknowledgment.

**Agent question**  
A structured request for owner input associated with an agent run. The run can retrieve the answer by question ID.

**Native approval**  
A CLI-issued request for a decision on a pending agent action.

**Hub**  
The Drover instance that owns shared state and coordinates owner actions across execution hosts.

**Spoke**  
The Drover instance on a managed remote execution host that connects its local agent runs to the hub.

**Map**  
A planning record owned by one project that names a destination and tracks the decision tickets needed to reach it.  
_Avoid_: Wayfinder map

**Frontier**  
The open, unblocked, unclaimed decision tickets on a map.

**Artifact**  
A work product or reference tracked in Drover, such as a document, pull request, or ticket. An attachment associates an artifact with related work.

**PR handoff**  
An agent's explicit request for the owner to take over a pull request.
