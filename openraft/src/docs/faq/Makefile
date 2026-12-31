all:
	python3 ./build_faq.py
	{ printf '%s\n\n' '<!-- Generated from faq.md by markdown-toc. Run `make doc`. -->'; \
	  markdown-toc faq.md; } > faq-toc.md
