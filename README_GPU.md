# Falcon OCR on Cloudflare Workers

The current Worker uses JavaScript model inference. The planned v0.1
acceptance program requires the linked Molt model driver to run under
`workerd` and return the expected OCR result. See the [v0.1 release
claim](docs/spec/PUBLIC_CLAIM_V0_1.md#the-claim).

- [Worker implementation and local model builds](deploy/cloudflare/README.md)
- [Falcon drivers](drivers/falcon/README.md)
- [Model inputs and artifact provenance](models/falcon-ocr/README.md)
