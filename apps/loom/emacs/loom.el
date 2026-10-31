;;; loom.el --- Emacs frontend for the Loom agent framework -*- lexical-binding: t; -*-

;; A thin client over the loom CLI app (apps/loom): `loom-chat` runs an
;; interactive session in a comint buffer, `loom-run` sends a one-shot
;; agent task to its own buffer, `loom-serve` starts the HTTP surface
;; and opens the web console. All authority stays with the launcher
;; script; this file only constructs command lines.

;;; Code:

(require 'comint)
(require 'url)

(defgroup loom nil "Loom agent framework frontend." :group 'applications)

(defcustom loom-cli-path nil
  "Absolute path to the loom launcher script (apps/loom/loom)."
  :type '(choice (const nil) (file :must-match t)))

(defcustom loom-provider-config nil
  "Provider JSON file the CLI reads (under a launcher-granted read root)."
  :type '(choice (const nil) (file :must-match t)))

(defcustom loom-root nil
  "Data root (LOOM_ROOT) passed to the launcher."
  :type '(choice (const nil) (directory)))

(defcustom loom-bind "127.0.0.1:7512"
  "Bind address for `loom-serve'."
  :type 'string)

(defun loom--require-cli ()
  (unless loom-cli-path
    (user-error "Set loom-cli-path to the loom launcher script (apps/loom/loom)"))
  loom-cli-path)

(defun loom--args ()
  (append (list "--provider-config" (or loom-provider-config
                                        (user-error "Set loom-provider-config")))
          (when loom-root (list "--root" loom-root))))

;;;###autoload
(defun loom-chat ()
  "Run an interactive Loom session in a comint buffer."
  (interactive)
  (let ((buffer (get-buffer-create "*loom-chat*")))
    (with-current-buffer buffer
      (apply #'make-comint-in-buffer "loom-chat" buffer
             (loom--require-cli) nil
             "chat" (loom--args)))
    (pop-to-buffer buffer)))

;;;###autoload
(defun loom-run (task)
  "Send TASK to the one-shot Loom agent loop in a fresh buffer."
  (interactive "sTask: ")
  (let ((buffer (get-buffer-create (format "*loom-run: %s*" task))))
    (with-current-buffer buffer
      (let ((inhibit-read-only t)) (erase-buffer)))
    (apply #'start-process "loom-run" buffer (loom--require-cli)
           "run" "--task" task (loom--args))
    (with-current-buffer buffer (comint-mode))
    (pop-to-buffer buffer)))

;;;###autoload
(defun loom-serve ()
  "Start the loom HTTP surface and open its web console."
  (interactive)
  (let ((buffer (get-buffer-create "*loom-serve*")))
    (with-current-buffer buffer
      (let ((inhibit-read-only t)) (erase-buffer)))
    (apply #'start-process "loom-serve" buffer (loom--require-cli)
           "serve" "--bind" loom-bind (loom--args))
    (with-current-buffer buffer (comint-mode))
    (pop-to-buffer buffer)
    (run-at-time 1 nil #'browse-url (format "http://%s/" loom-bind))))

(provide 'loom)
;;; loom.el ends here
