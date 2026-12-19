> Written with Codex.

# Trust Store Client

## Agent enrollment

```text
╭─────────────────╮                        ╭───────────────────────────────────╮
│      Agent      │<──── Session Code ─────│              Server               │
╰────────┬────────╯                        ╰───────────────────────────┬───────╯
         │                                         ^                   │
         │ Join Code                               │                   │
         │ (external channel)                      │                   │
         │                                         │                   │
┌────────┼─────────────────────────────────────────┼───────────────────┼──────────┐
│        │                 CLIENT                  │                   │          │
│        v                                         │                   │          │
│  ╭──────────────────────╮                        │                   │          │
│  │       Add Agent      │                        │                   │          │
│  ╰──────────┬───────────╯                        │                   │          │
│             │                                    │                   │          │
│             │ Public Key                 Truststore Block    Truststore Block   │
│             v                                    │                   │          │
│  ╭──────────────────────╮                        │                   │          │
│  │   TrustStoreClient   │────────────────────────╯                   │          │
│  ╰──────────────────────╯                                            │          │
│             ^                                                        v          │
│             │                                          ╭─────────────────────╮  │
│             │                BlockDigest               │     TrustStore      │  │
│             ╰─────────────── (broadcast) ──────────────│     Subscriber      │  │
│                                                        ╰─────────────────────╯  │
└─────────────────────────────────────────────────────────────────────────────────┘
```

- The server sends the session code.
- The agent generates the join code.
- The user enters it in Add Agent.
- Add Agent passes the agent's public key to the trust store client.
- The trust store client issues the certificate.
- It submits a Truststore Block to the server.
- The server broadcasts the block.
- The subscriber applies the block.
- The subscriber broadcasts the digest locally.
- The trust store client confirms the digest matches.
- Add Agent sends the certificate and trust store to the agent.
