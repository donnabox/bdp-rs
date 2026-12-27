---
package: warehouse
version: 1.0.0
authority: urn:example:warehouse
imports:
  model:
    authority: urn:bdp:rc7:d28d8d43034e0661cd027cb6e4766da89c0d23d4a86029f7464e1760e6e4a47c:model
    version: 0.2.3
beadTypes:
  Bin:
    refines: model.Bead
    properties:
      rack:
        type: string
      capacity:
        type: model.integer
        optional: true
---
# Bin
