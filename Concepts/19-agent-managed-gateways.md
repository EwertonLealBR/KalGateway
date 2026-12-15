# Agents operate gateways within human policy

**Direction for future work.** Humans define what may change, who approves it and what evidence must be retained. Agents should handle routine operations within those boundaries. A person must be able to see why an action happened, stop further changes and restore a known configuration.

## What can we do today?

Agents can inspect node summaries, trends and configuration changes through read-only Scope tools. They can also call permitted models, MCP servers and A2A agents with caller keys. Operators can inspect metrics, usage, active revisions, warnings and the change log. A human can review a proposed configuration outside KalGateway and apply it through the console or control API.

The shared admin token grants broad control. Keep it out of agents and prompts. Monitor mode changes the layout and refresh interval only. It grants no read-only protection. Use [named control identities](../docs/policies.md) for attributable changes and a viewer role for read-only access. The optional usage journal protects pending events during store outages. Neither is a complete audit trail.

## What should a delegated change look like?

Suppose an approved local model is timing out. A human has authorized small traffic shifts between two named on-site targets. Both must enforce the same content policy. Sending data off site, adding a provider, changing budgets or relaxing a guardrail requires separate approval.

| Step | What the operator should be able to verify |
|---|---|
| Observe | The agent has read-only access to the relevant metrics. It shows the observation window, error counts and active revision. |
| Propose | A structured diff moves 5% of traffic to the second target. It includes the reason, expected effect, expiry and rollback criteria. |
| Decide | An independent policy check validates identity, scope, destination and approval. Deny a policy violation even when the agent recommends it. |
| Apply | A short-lived grant permits only the approved diff. Reject the change if the base revision has moved. |
| Verify | Compare errors and tail latency against the original route. Stop if evidence is missing. Roll back on regression and request review. |
| Account | Record the actor, policy version, evidence, decision, approver, before and after revisions, and outcome in tamper-evident storage. Exclude secrets and raw prompts. |

## What should we build first?

Start with scoped read-only identities and a machine-readable list of permitted operations. Add proposal validation and dry runs before enabling writes. Follow with revision checks, explicit approvals, expiring grants and verified rollback. A disconnected node should keep serving its last approved configuration and reject changes it cannot authorize.

The human console should surface pending decisions, recent autonomous actions, rejected proposals and a way to pause delegation. Test a stale proposal, revoked grant, compromised tool response and failed rollback before enabling unattended changes. Policy enforcement must remain independent of the agent's instructions.

Next, see the built-in [AI Gateway Scope and AI Gateway Watch](20-scope-and-watch.md).
