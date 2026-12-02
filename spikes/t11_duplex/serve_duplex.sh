export PATH=/usr/local/cuda/bin:$HOME/openvoice/venv-omni/bin:$PATH CUDA_HOME=/usr/local/cuda
cd ~/openvoice
exec vllm-omni serve openbmb/MiniCPM-o-4_5 --omni --deploy-config $HOME/openvoice/minicpmo_gn100.yaml --trust-remote-code --host 127.0.0.1 --port 8097
