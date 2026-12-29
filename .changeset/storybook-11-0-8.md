---
npm/caliper-docgen-storybook: patch
---

**Works with Storybook 11.0.8.** Storybook 11.0.8 asks docgen providers for several components in one call; the addon now answers those calls, so argTypes and Controls come from caliper-docgen again instead of failing to find the story file.

- How to adopt: upgrade the addon. Storybook 11.0.0 to 11.0.7 keep working with it; the peer range is still `^11.0.0`.
