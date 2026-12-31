;; Code completion from your llm-box (Emacs 29 or newer; package minuet from GNU ELPA).
;; TAB takes the suggestion, M-RET its first line, C-g or typing on drops it.
(defun llm-box-code-around-cursor (_)
  "20 to 40 lines before the cursor and 10 after it, for the model.
They begin at every 20th line: the model then reads only what is new since the last letter."
  (let ((from (save-excursion (forward-line (- (+ 20 (mod (line-number-at-pos) 20)))) (point)))
        (to (line-end-position 11)))
    (format "<|fim_prefix|>%s<|fim_suffix|>%s<|fim_middle|>"
            (buffer-substring-no-properties (max from (- (point) 3500)) (point))
            (buffer-substring-no-properties (point) (min to (+ (point) 1000))))))
(use-package minuet
  :ensure t
  :hook (prog-mode . minuet-auto-suggestion-mode)
  :bind (:map minuet-active-mode-map
              ("TAB" . minuet-accept-suggestion)
              ("M-RET" . minuet-accept-suggestion-line)
              ("C-g" . minuet-dismiss-suggestion))
  :config
  (setq minuet-provider 'openai-fim-compatible
        minuet-n-completions 1
        minuet-request-timeout 10 ; the first one in a file, on a slow processor
        minuet-auto-suggestion-debounce-delay 0.2
        minuet-auto-suggestion-throttle-delay 0.4)
  (cl-loop for (key value) on
           (list :name "llm-box" :model "llm-box"
                 :end-point "{ADDRESS}"
                 :api-key (lambda () "{KEY}")
                 :template (list :prompt #'llm-box-code-around-cursor)
                 :optional (list :max_tokens 48 :temperature 0 :stop ["\n\n"]))
           by #'cddr
           do (setq minuet-openai-fim-compatible-options
                    (plist-put minuet-openai-fim-compatible-options key value))))
